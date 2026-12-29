#!/usr/bin/env python3
"""Publica una actualización de OrbytOS.

    python tools\\publish_update.py 1.1.0 "Primera novedad" "Segunda novedad"
    python tools\\publish_update.py 1.1.0 "Novedad" --push      # además hace commit y push

Qué hace:
  1. Sube el número de compilación en crates/orbyt-kernel/src/version.rs y compila.
  2. Comprime BOOTX64.EFI y lo sube a Cloud Storage de OxtraCloud con un enlace público.
     Necesita tu clave de Cloud Storage (oxfs_…) en
     %USERPROFILE%\\.orbytos\\oxtracloud-storage-key.txt. Sin ella, te deja el archivo
     listo, lo subes tú desde la consola de OxtraCloud y pegas aquí el enlace.
  3. Descarga el archivo desde ese enlace para comprobar que es el mismo.
  4. Escribe orbytos-update.txt en el repositorio ErikCDN: un JSON firmado con la versión,
     las novedades y el enlace. Al subir ese repositorio, los equipos con OrbytOS la
     encuentran, la descargan y la instalan.

El enlace ("url" y "mirror") es lo único del JSON que no va firmado: si mueves el archivo
puedes cambiarlo a mano. Todo lo demás lo cubre la firma.

Quien tenga la clave de firma (%USERPROFILE%\\.orbytos\\update-signing-key.pem) puede
publicar actualizaciones: guarda una copia en lugar seguro y no la subas a ningún sitio.
Si se pierde, los OrbytOS ya instalados no aceptarán más actualizaciones.
"""

import argparse
import datetime
import gzip
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VERSION_RS = ROOT / "crates" / "orbyt-kernel" / "src" / "version.rs"
UPDATER_RS = ROOT / "crates" / "orbyt-ui" / "src" / "updater.rs"
CDN = Path.home() / "Documents" / "GitHub" / "ErikCDN"
SECRETS = Path.home() / ".orbytos"
SIGN_KEY = SECRETS / "update-signing-key.pem"
STORAGE_KEY = SECRETS / "oxtracloud-storage-key.txt"

LATEST = "orbytos-update.txt"
MAGIC = "ORBYTOS-UPDATE-2"
# s.erikhub.com goes straight to OxtraCloud; oxtracloud.com goes through Vercel.
FAST = "https://s.erikhub.com"
MAIN = "https://oxtracloud.com"
API = "/oxtracloudservices/storage/v1"
FOLDER = "orbytos"
# The boot partition (54 MiB) holds the running system and the new one at the same time.
MAX_EFI = 26 * 1024 * 1024
MAX_PACKED = 32 * 1024 * 1024


def fail(msg: str) -> None:
    sys.exit(f"ERROR: {msg}")


# ───────────────────────────── signature ─────────────────────────────


def find_openssl() -> str:
    git = Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "Git"
    for c in (git / "mingw64" / "bin" / "openssl.exe", git / "usr" / "bin" / "openssl.exe"):
        if c.exists():
            return str(c)
    found = shutil.which("openssl")
    if not found:
        fail("no encuentro openssl (viene con Git para Windows).")
    return found


def openssl(*args: str) -> bytes:
    r = subprocess.run([find_openssl(), *args], capture_output=True)
    if r.returncode != 0:
        fail("openssl: " + r.stderr.decode(errors="replace"))
    return r.stdout


def check_sign_key() -> None:
    """The private key must be the pair of the public key built into OrbytOS."""
    if not SIGN_KEY.exists():
        fail(f"falta la clave de firma: {SIGN_KEY}")
    src = UPDATER_RS.read_text(encoding="utf-8")
    m = re.search(r'const UPDATE_KEY: &str = "([0-9a-f\\\s]+)";', src)
    if not m:
        fail("no encuentro UPDATE_KEY en updater.rs")
    embedded = re.sub(r"[^0-9a-f]", "", m.group(1))
    public = openssl("ec", "-in", str(SIGN_KEY), "-pubout", "-outform", "DER")[-65:].hex()
    if public != embedded:
        fail("la clave de firma no es la que OrbytOS conoce: rechazaría la actualización.")


def signed_text(r: dict) -> bytes:
    """What the signature covers: must match `signed_text` in updater.rs."""
    keys = ("version", "build", "date", "packed_size", "packed_sha256", "size", "sha256")
    lines = [MAGIC, *(f"{k}={r[k]}" for k in keys), *(f"note={n}" for n in r["notes"])]
    return ("\n".join(lines) + "\n").encode("utf-8")


def sign(body: bytes) -> str:
    with tempfile.TemporaryDirectory() as t:
        msg, sig, pub = Path(t) / "m", Path(t) / "s", Path(t) / "p"
        msg.write_bytes(body)
        openssl("dgst", "-sha256", "-sign", str(SIGN_KEY), "-out", str(sig), str(msg))
        openssl("ec", "-in", str(SIGN_KEY), "-pubout", "-out", str(pub))
        openssl("dgst", "-sha256", "-verify", str(pub), "-signature", str(sig), str(msg))
        return sig.read_bytes().hex()


# ───────────────────────────── OxtraCloud ─────────────────────────────


def http(method: str, url: str, headers: dict | None = None, body: bytes | None = None, limit: int = MAX_PACKED) -> bytes:
    # Cloudflare rejects Python's default User-Agent.
    req = urllib.request.Request(url, data=body, method=method, headers={"User-Agent": "Mozilla/5.0", **(headers or {})})
    with urllib.request.urlopen(req, timeout=120) as r:
        return r.read(limit + 1)


def explain(e: Exception) -> str:
    if isinstance(e, urllib.error.HTTPError):
        try:
            j = json.loads(e.read(4096))
            return f"{e.code} {j.get('code', '')} {j.get('error', '')}".strip()
        except (ValueError, OSError, AttributeError):
            return f"{e.code} {e.reason}"
    return str(e)


def storage_key() -> str | None:
    if not STORAGE_KEY.exists():
        return None
    key = STORAGE_KEY.read_text(encoding="utf-8-sig").strip()
    if not re.fullmatch(r"oxfs_[!-~]+", key):
        fail(f"{STORAGE_KEY} no contiene una clave de Cloud Storage (empiezan por oxfs_).")
    return key


class Storage:
    """OxtraCloud's Cloud Storage API (https://oxtracloud.com/docs)."""

    def __init__(self, key: str):
        self.auth = {"X-Oxtra-Key": key}
        self.base = FAST + API
        try:
            http("GET", self.base + "/ping")
        except OSError:
            self.base = MAIN + API
        try:
            self.call("GET", "/usage")
        except OSError as e:
            fail(f"OxtraCloud no acepta la clave o no responde: {explain(e)}")

    def call(self, method: str, path: str, data: dict | None = None) -> dict:
        body = json.dumps(data).encode() if data is not None else None
        extra = {"Content-Type": "application/json"} if data is not None else {}
        return json.loads(http(method, self.base + path, {**self.auth, **extra}, body) or b"{}")

    def upload(self, path: str, data: bytes) -> str:
        """Uploads `data` and returns its public link."""
        up = self.call("POST", "/uploads", {"path": path, "size": len(data), "type": "application/octet-stream"})
        # Pieces must be multiples of 2 MiB; the server says how big.
        step = int(up["chunk"])
        for at in range(0, len(data), step):
            url = f"{self.base}/uploads/{urllib.parse.quote(str(up['id']), safe='')}?offset={at}"
            for attempt in range(4):
                try:
                    http("PUT", url, {**self.auth, "Content-Type": "application/octet-stream"}, data[at:at + step])
                    break
                except OSError as e:
                    if attempt == 3:
                        raise
                    print(f"  Reintentando ({explain(e)})")
                    time.sleep(2 * (attempt + 1))
            print(f"  Subido {min(at + step, len(data)) * 100 // len(data)} %")
        return self.call("POST", "/shares", {"path": path})["url"]


def direct_links(share: str, filename: str) -> list[str]:
    """From a share link (…/f/<id>) to the addresses of the file itself."""
    u = urllib.parse.urlsplit(share.strip())
    m = re.match(r"/f/([A-Za-z0-9_-]+)", u.path)
    if u.scheme != "https" or f"https://{u.netloc}" not in (FAST, MAIN) or not m:
        fail(f"no es un enlace público de OxtraCloud: {share}")
    tail = f"/f/{m.group(1)}/{urllib.parse.quote(filename)}"
    return [FAST + tail, MAIN + tail]


def working_links(links: list[str], packed: bytes) -> list[str]:
    """Only the links that really give back the same file."""
    good = []
    for link in links:
        try:
            got = http("GET", link)
        except OSError as e:
            print(f"  {link}: {explain(e)}")
            continue
        if got == packed:
            good.append(link)
            print(f"  {link}: correcto")
        else:
            print(f"  {link}: lo que devuelve no es el archivo subido")
    if not good:
        fail("el archivo no se puede descargar desde OxtraCloud; no se ha publicado nada.")
    if not good[0].startswith(FAST):
        print("AVISO: solo funciona oxtracloud.com, así que las descargas gastarán tráfico de Vercel.")
    return good


# ───────────────────────────── release ─────────────────────────────


def published_build(cdn: Path) -> int:
    f = cdn / LATEST
    if not f.exists():
        return 0
    try:
        return int(json.loads(f.read_text(encoding="utf-8-sig"))["build"])
    except (ValueError, KeyError, TypeError):
        fail(f"{f} está dañado: arréglalo o bórralo antes de publicar.")


def compile_release(version: str, build: int) -> Path:
    old = VERSION_RS.read_bytes()
    text = old.decode("utf-8")
    text, a = re.subn(r'pub const VERSION: &str = "[^"]*";', f'pub const VERSION: &str = "{version}";', text)
    text, b = re.subn(r"const RELEASE_BUILD: u32 = \d+;", f"const RELEASE_BUILD: u32 = {build};", text)
    if a != 1 or b != 1:
        fail("version.rs no tiene el formato esperado")
    # Test switches (ORBYT_TEST_BUILD, ORBYT_*_SELFTEST…) must never reach a release.
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("ORBYT_")}
    try:
        VERSION_RS.write_bytes(text.encode("utf-8"))
        r = subprocess.run(["cargo", "build", "--release"], cwd=ROOT, env=env)
        if r.returncode != 0:
            fail("la compilación ha fallado; no se ha publicado nada.")
        sys.path.insert(0, str(ROOT / "tools"))
        from make_disk_image import find_efi_binary
        return find_efi_binary()
    except BaseException:
        VERSION_RS.write_bytes(old)
        raise


def pack(efi: bytes) -> bytes:
    if efi[:2] != b"MZ":
        fail("el archivo compilado no es un ejecutable UEFI")
    if len(efi) > MAX_EFI:
        fail(f"OrbytOS ocupa {len(efi)} bytes: no caben dos copias en la partición de arranque.")
    return gzip.compress(efi, 9, mtime=0)


def write_latest(cdn: Path, efi: bytes, packed: bytes, version: str, build: int, notes: list[str], links: list[str]) -> None:
    r = {
        "format": MAGIC,
        "app": "OrbytOS",
        "version": version,
        "build": build,
        "date": datetime.date.today().isoformat(),
        "notes": [" ".join(n.split()) for n in notes],
        "url": links[0],
        **({"mirror": links[1]} if len(links) > 1 else {}),
        "packed_size": len(packed),
        "packed_sha256": hashlib.sha256(packed).hexdigest(),
        "size": len(efi),
        "sha256": hashlib.sha256(efi).hexdigest(),
    }
    r["sig"] = sign(signed_text(r))
    (cdn / LATEST).write_text(json.dumps(r, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n")


def ask_for_link(packed: bytes, filename: str) -> str:
    out = ROOT / "build" / "updates"
    out.mkdir(parents=True, exist_ok=True)
    (out / filename).write_bytes(packed)
    print(f"\nNo hay clave en {STORAGE_KEY}, así que súbelo tú:\n"
          f"  1. En la consola de OxtraCloud, en Cloud Storage, sube {out / filename}\n"
          "  2. Botón derecho sobre el archivo > Compartir con enlace.")
    try:
        return input("Pega aquí el enlace: ")
    except EOFError:
        fail("falta el enlace; no se ha publicado nada.")


def main() -> None:
    ap = argparse.ArgumentParser(description="Publica una actualización de OrbytOS.")
    ap.add_argument("version", help="por ejemplo 1.1.0")
    ap.add_argument("notes", nargs="+", help="novedades, una por argumento")
    ap.add_argument("--cdn", type=Path, default=CDN, help="repositorio de ErikCDN")
    ap.add_argument("--push", action="store_true", help="hace commit y push de ErikCDN")
    ap.add_argument("--efi", type=Path, help="(pruebas) usa este .efi sin compilar; requiere --build y --link")
    ap.add_argument("--build", type=int, help="(pruebas) número de compilación de --efi")
    ap.add_argument("--link", help="(pruebas) enlace directo, sin subir nada; el archivo queda junto al JSON")
    a = ap.parse_args()
    if not re.fullmatch(r"\d+(\.\d+){1,3}", a.version):
        fail("la versión debe ser como 1.1.0")
    testing = bool(a.efi)
    if bool(a.build) != testing or bool(a.link) != testing:
        fail("--efi, --build y --link van juntos")
    if testing and (a.push or a.cdn.resolve() == CDN.resolve()):
        fail("las pruebas no se publican: indica otra carpeta con --cdn y quita --push")
    if not a.cdn.is_dir():
        fail(f"no existe {a.cdn}")
    check_sign_key()
    try:
        if testing:
            efi = a.efi.read_bytes()
            packed = pack(efi)
            (a.cdn / f"OrbytOS-{a.version}-{a.build}.bin").write_bytes(packed)
            write_latest(a.cdn, efi, packed, a.version, a.build, a.notes, [a.link])
            print(f"Prueba lista en {a.cdn}")
            return
        key = storage_key()
        storage = Storage(key) if key else None  # a bad key shows up before compiling
        m = re.search(r"const RELEASE_BUILD: u32 = (\d+);", VERSION_RS.read_text(encoding="utf-8"))
        build = max(int(m.group(1)) if m else 0, published_build(a.cdn)) + 1
        efi = compile_release(a.version, build).read_bytes()
        packed = pack(efi)
        filename = f"OrbytOS-{a.version}-{build}.bin"
        print(f"OrbytOS {a.version} (compilación {build}): {len(efi)} bytes, {len(packed)} para descargar.")
        if storage:
            print("Subiendo a OxtraCloud…")
            try:
                share = storage.upload(f"{FOLDER}/{filename}", packed)
            except (OSError, KeyError, ValueError) as e:
                fail(f"no se pudo subir a OxtraCloud: {explain(e)}. No se ha publicado nada.")
        else:
            share = ask_for_link(packed, filename)
        print("Comprobando la descarga…")
        links = working_links(direct_links(share, filename), packed)
        write_latest(a.cdn, efi, packed, a.version, build, a.notes, links)
    except OSError as e:
        fail(f"no se pudo leer o escribir ({e}). Si Windows lo bloquea por el «acceso controlado a carpetas», "
             "permite python.exe en Seguridad de Windows > Protección contra ransomware.")
    if a.push:
        for cmd in (["add", LATEST], ["commit", "-m", f"OrbytOS {a.version} ({build})", "--", LATEST], ["push"]):
            if subprocess.run(["git", "-C", str(a.cdn), *cmd]).returncode != 0:
                fail(f"git ha fallado; {LATEST} está listo: súbelo con GitHub Desktop.")
        print("Publicada. El CDN tarda un minuto en servirla.")
    else:
        print(f"Lista en {a.cdn / LATEST}\nPara publicarla, haz commit y push de ErikCDN (GitHub Desktop).")


if __name__ == "__main__":
    main()
