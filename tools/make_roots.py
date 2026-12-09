"""Builds OrbytOS's trusted root certificate store.

Reads a PEM bundle of root CAs (by default the Mozilla bundle that Git for Windows ships,
the same list Firefox and curl trust) and writes `crates/orbyt-kernel/src/net/roots.bin`:
a sequence of [u16 big-endian length][DER certificate] records that the kernel embeds
with `include_bytes!` and uses to verify TLS server certificates.

Usage: python tools/make_roots.py [bundle.pem]
"""
import base64
import os
import sys

DEFAULT_BUNDLES = [
    r"C:\Program Files\Git\mingw64\etc\ssl\certs\ca-bundle.crt",
    "/etc/ssl/certs/ca-certificates.crt",
]


def main() -> int:
    src = sys.argv[1] if len(sys.argv) > 1 else next((p for p in DEFAULT_BUNDLES if os.path.exists(p)), None)
    if not src:
        print("No se encontró un paquete de certificados raíz; pásalo como argumento.")
        return 1
    text = open(src, encoding="ascii", errors="ignore").read()
    ders = []
    for block in text.split("-----BEGIN CERTIFICATE-----")[1:]:
        b64 = block.split("-----END CERTIFICATE-----")[0]
        der = base64.b64decode("".join(b64.split()))
        if 0 < len(der) < 65536:
            ders.append(der)
    out = os.path.join(os.path.dirname(__file__), "..", "crates", "orbyt-kernel", "src", "net", "roots.bin")
    with open(out, "wb") as f:
        for d in ders:
            f.write(len(d).to_bytes(2, "big"))
            f.write(d)
    print(f"{len(ders)} certificados raíz -> {os.path.normpath(out)} ({os.path.getsize(out)} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
