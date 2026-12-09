#!/usr/bin/env python3
"""
Puente multimedia local para OrbytOS (VirtualBox NAT 10.0.2.2 <-> Host 127.0.0.1).

Expone la cámara web real (OpenCV / DirectShow / Media Foundation) y el micrófono
real del equipo anfitrión (Windows winmm.dll waveIn) en http://127.0.0.1:18442.
"""

from __future__ import annotations

import base64
import collections
import ctypes
from ctypes import wintypes
import hmac
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import math
import os
import queue
import re
import secrets
import signal
import socket
import struct
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from urllib.parse import parse_qs, quote, unquote, urlparse

try:
    import cv2
except Exception as exc:  # pragma: no cover
    print(f"[OrbytBridge] ERROR: falta opencv-python-headless ({exc})", file=sys.stderr)
    sys.exit(1)

try:
    import numpy as np
except Exception:  # pragma: no cover
    np = None

try:
    from PIL import Image
except Exception:  # pragma: no cover
    Image = None


BRIDGE_HOST = os.environ.get("ORBYT_BRIDGE_HOST", "0.0.0.0")
BRIDGE_PORT = int(os.environ.get("ORBYT_BRIDGE_PORT", "18442"))


def _is_virtual_or_loopback_ip(ip: str) -> bool:
    return (
        not ip
        or ip.startswith("127.")
        or ip.startswith("169.254.")
        or ip.startswith("192.168.56.")
        or ip.startswith("172.16.")
        or ip.startswith("172.17.")
        or ip.startswith("172.18.")
        or ip.startswith("172.19.")
        or ip.startswith("172.20.")
        or ip.startswith("172.21.")
        or ip.startswith("172.22.")
        or ip.startswith("172.23.")
        or ip.startswith("172.24.")
        or ip.startswith("172.25.")
        or ip.startswith("172.26.")
        or ip.startswith("172.27.")
        or ip.startswith("172.28.")
        or ip.startswith("172.29.")
        or ip.startswith("172.30.")
        or ip.startswith("172.31.")
    )


def detect_lan_ip() -> str:
    env_ip = (os.environ.get("ORBYT_LAN_IP") or "").strip()
    if env_ip:
        return env_ip
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.settimeout(0.5)
            s.connect(("8.8.8.8", 80))
            ip = s.getsockname()[0]
            if ip and not ip.startswith("127."):
                return ip
    except Exception:
        pass
    try:
        candidates: list[str] = []
        for info in socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET):
            ip = info[4][0]
            if ip and not ip.startswith("127.") and ip not in candidates:
                candidates.append(ip)
        for ip in candidates:
            if not _is_virtual_or_loopback_ip(ip):
                return ip
        for ip in candidates:
            if not ip.startswith("169.254."):
                return ip
    except Exception:
        pass
    return "127.0.0.1"


_OWN_IPS_LOCK = threading.Lock()
_OWN_IPS_CACHE: tuple[float, set[str]] = (0.0, {"127.0.0.1", "::1"})


def _get_own_local_ips() -> set[str]:
    global _OWN_IPS_CACHE
    now = time.monotonic()
    with _OWN_IPS_LOCK:
        ts, cached = _OWN_IPS_CACHE
        if now - ts < 15.0:
            return cached
        ips = {"127.0.0.1", "::1", "::ffff:127.0.0.1"}
        try:
            for info in socket.getaddrinfo(socket.gethostname(), None):
                addr = info[4][0]
                if addr:
                    ips.add(addr)
        except Exception:
            pass
        lan = detect_lan_ip()
        if lan:
            ips.add(lan)
        _OWN_IPS_CACHE = (now, ips)
        return ips


class CameraManager:
    """Gestiona la captura bajo demanda desde la cámara web real del portátil."""

    def __init__(self, device_index: int = 0) -> None:
        self._device_index = device_index
        self._lock = threading.Lock()
        self._cap = None
        self._running = False
        self._thread: threading.Thread | None = None
        self._latest_bgr = None
        self._latest_ts = 0.0
        self._backend_name = "none"
        self._last_error = ""

    def is_active(self) -> bool:
        with self._lock:
            return self._running

    def start(self) -> tuple[bool, str]:
        with self._lock:
            if self._running:
                return True, f"already_running:{self._backend_name}"
            self._running = True
            self._last_error = ""
            self._backend_name = "opening"
            self._thread = threading.Thread(
                target=self._capture_loop, name="orbyt-camera-loop", daemon=True
            )
            self._thread.start()
            return True, "starting"

    def _open_camera(self):
        backends = [
            ("dshow", getattr(cv2, "CAP_DSHOW", 700)),
            ("msmf", getattr(cv2, "CAP_MSMF", 1400)),
            ("any", getattr(cv2, "CAP_ANY", 0)),
        ]
        for name, api_pref in backends:
            with self._lock:
                if not self._running:
                    return None, "stopped", None
            try:
                candidate = cv2.VideoCapture(self._device_index, api_pref)
                if candidate is not None and candidate.isOpened():
                    # Máxima calidad: MJPG permite 1080p/720p a 30 fps en casi todas las webcams.
                    try:
                        candidate.set(cv2.CAP_PROP_FOURCC, cv2.VideoWriter_fourcc(*"MJPG"))
                    except Exception:
                        pass
                    for (rw, rh) in ((3840, 2160), (2560, 1440), (1920, 1080), (1280, 720), (640, 480)):
                        candidate.set(cv2.CAP_PROP_FRAME_WIDTH, rw)
                        candidate.set(cv2.CAP_PROP_FRAME_HEIGHT, rh)
                        gw = int(candidate.get(cv2.CAP_PROP_FRAME_WIDTH) or 0)
                        gh = int(candidate.get(cv2.CAP_PROP_FRAME_HEIGHT) or 0)
                        if gw >= rw and gh >= rh:
                            break
                    candidate.set(cv2.CAP_PROP_FPS, 30)
                    try:
                        candidate.set(cv2.CAP_PROP_BUFFERSIZE, 1)
                    except Exception:
                        pass
                    ok, frame = candidate.read()
                    if ok and frame is not None and frame.size > 0:
                        warm_deadline = time.monotonic() + 0.8
                        while frame.mean() < 3.0 and time.monotonic() < warm_deadline:
                            with self._lock:
                                if not self._running:
                                    candidate.release()
                                    return None, "stopped", None
                            ok2, f2 = candidate.read()
                            if ok2 and f2 is not None and f2.size > 0:
                                frame = f2
                            time.sleep(0.04)
                        return candidate, name, frame
                    candidate.release()
                elif candidate is not None:
                    candidate.release()
            except Exception as exc:
                with self._lock:
                    self._last_error = str(exc)
        return None, "none", None

    def _capture_loop(self) -> None:
        cap, backend_used, first_frame = self._open_camera()
        if cap is None:
            with self._lock:
                self._running = False
                self._backend_name = "none"
                if not self._last_error:
                    self._last_error = "no_webcam_opened"
            return

        with self._lock:
            if not self._running:
                try:
                    cap.release()
                except Exception:
                    pass
                return
            self._cap = cap
            self._backend_name = backend_used
            self._latest_bgr = first_frame
            self._latest_ts = time.monotonic()

        try:
            while True:
                with self._lock:
                    if not self._running or self._cap is None:
                        break
                    cur_cap = self._cap

                ok, frame = cur_cap.read()
                if ok and frame is not None and frame.size > 0:
                    with self._lock:
                        if not self._running:
                            break
                        self._latest_bgr = frame
                        self._latest_ts = time.monotonic()
                    time.sleep(0.025)
                else:
                    time.sleep(0.05)
        finally:
            with self._lock:
                self._cap = None
                self._running = False
                self._latest_bgr = None
            try:
                cap.release()
            except Exception:
                pass

    def stop(self) -> None:
        thread_to_join = None
        with self._lock:
            self._running = False
            thread_to_join = self._thread
            self._thread = None
        if thread_to_join is not None and thread_to_join.is_alive():
            thread_to_join.join(timeout=2.5)
        with self._lock:
            self._latest_bgr = None

    @staticmethod
    def _fit(frame, width: int, height: int, max_w: int, max_h: int):
        """Escala manteniendo la proporción para caber en width x height (sin deformar)."""
        fh, fw = frame.shape[:2]
        bw = max(16, min(max_w, width, fw))
        bh = max(16, min(max_h, height, fh))
        s = min(bw / fw, bh / fh)
        w, h = max(16, int(round(fw * s))), max(16, int(round(fh * s)))
        if (w, h) == (fw, fh):
            return frame
        interp = cv2.INTER_AREA if s < 1.0 else cv2.INTER_CUBIC
        return cv2.resize(frame, (w, h), interpolation=interp)

    def resolution(self) -> tuple[int, int]:
        with self._lock:
            if self._latest_bgr is None:
                return 0, 0
            h, w = self._latest_bgr.shape[:2]
            return w, h

    def get_frame_jpeg(self, width: int, height: int, quality: int = 90) -> bytes | None:
        with self._lock:
            frame = None if self._latest_bgr is None else self._latest_bgr.copy()
        if frame is None:
            return None
        resized = self._fit(frame, width, height, 1920, 1080)
        q = max(40, min(97, quality))
        ok, enc = cv2.imencode(".jpg", resized, [int(cv2.IMWRITE_JPEG_QUALITY), q])
        return bytes(enc) if ok else None

    def get_frame_raw(self, width: int, height: int) -> bytes | None:
        with self._lock:
            frame = None if self._latest_bgr is None else self._latest_bgr.copy()
        if frame is None:
            return None

        resized = self._fit(frame, width, height, 1280, 720)
        h, w = resized.shape[:2]
        rgba = cv2.cvtColor(resized, cv2.COLOR_BGR2RGBA)
        return b"ORBC1" + struct.pack("<HH", w, h) + rgba.tobytes()

    def capture_png(self, width: int = 320, height: int = 240) -> bytes | None:
        started_here = False
        if not self.is_active():
            ok, _ = self.start()
            if not ok:
                return None
            started_here = True

        # Wait briefly if a frame has not settled yet.
        deadline = time.monotonic() + 1.0
        frame = None
        while time.monotonic() < deadline:
            with self._lock:
                if self._latest_bgr is not None:
                    frame = self._latest_bgr.copy()
                    break
            time.sleep(0.03)

        if started_here:
            self.stop()

        if frame is None:
            return None

        # w/h <= 0 → resolución nativa completa de la cámara (máxima calidad).
        if width <= 0 or height <= 0:
            resized = frame
        else:
            resized = self._fit(frame, width, height, 3840, 2160)

        if Image is not None:
            rgb = cv2.cvtColor(resized, cv2.COLOR_BGR2RGB)
            img = Image.fromarray(rgb)
            buf = io.BytesIO()
            img.save(buf, format="PNG", compress_level=4)
            return buf.getvalue()

        ok, enc = cv2.imencode(".png", resized)
        return bytes(enc) if ok else None

    def get_frame_png_or_synth(self, width: int = 160, height: int = 120) -> bytes:
        with self._lock:
            frame = None if self._latest_bgr is None else self._latest_bgr.copy()
        if frame is not None:
            resized = self._fit(frame, width, height, 640, 480)
            if Image is not None:
                rgb = cv2.cvtColor(resized, cv2.COLOR_BGR2RGB)
                buf = io.BytesIO()
                Image.fromarray(rgb).save(buf, format="PNG")
                return buf.getvalue()
            ok, enc = cv2.imencode(".png", resized)
            if ok:
                return bytes(enc)

        # Sin cámara encendida no se inventa imagen: la app debe usar CameraKit (/camera/start).
        return b""


class _WAVEFORMATEX(ctypes.Structure):
    _pack_ = 1
    _fields_ = [
        ("wFormatTag", wintypes.WORD),
        ("nChannels", wintypes.WORD),
        ("nSamplesPerSec", wintypes.DWORD),
        ("nAvgBytesPerSec", wintypes.DWORD),
        ("nBlockAlign", wintypes.WORD),
        ("wBitsPerSample", wintypes.WORD),
        ("cbSize", wintypes.WORD),
    ]


class _WAVEHDR(ctypes.Structure):
    _fields_ = [
        ("lpData", ctypes.POINTER(ctypes.c_char)),
        ("dwBufferLength", wintypes.DWORD),
        ("dwBytesRecorded", wintypes.DWORD),
        ("dwUser", ctypes.c_size_t),
        ("dwFlags", wintypes.DWORD),
        ("dwLoops", wintypes.DWORD),
        ("lpNext", ctypes.c_void_p),
        ("reserved", ctypes.c_size_t),
    ]


class MicroManager:
    """Captura audio real del micrófono de Windows mediante winmm.dll waveIn."""

    WAVE_MAPPER = 0xFFFFFFFF
    WAVE_FORMAT_PCM = 1
    WHDR_DONE = 0x00000001
    SAMPLE_RATE = 44100
    CHANNELS = 2
    BITS_PER_SAMPLE = 16
    CHUNK_SAMPLES = 2205  # 50 ms por buffer
    NUM_BUFFERS = 4

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._running = False
        self._thread: threading.Thread | None = None
        self._hwi = wintypes.HANDLE()
        self._buffers: list[tuple[_WAVEHDR, ctypes.Array[ctypes.c_char]]] = []
        self._latest_level = 0
        self._latest_bars = [8] * 16
        self._ring_pcm: collections.deque[bytes] = collections.deque(maxlen=80)  # ~4s
        self._last_error = ""

        self._winmm = None
        if sys.platform == "win32":
            self._setup_winmm()

    def _setup_winmm(self) -> None:
        winmm = ctypes.WinDLL("winmm", use_last_error=True)
        winmm.waveInGetNumDevs.argtypes = []
        winmm.waveInGetNumDevs.restype = wintypes.UINT

        winmm.waveInOpen.argtypes = [
            ctypes.POINTER(wintypes.HANDLE),
            wintypes.UINT,
            ctypes.POINTER(_WAVEFORMATEX),
            ctypes.c_size_t,
            ctypes.c_size_t,
            wintypes.DWORD,
        ]
        winmm.waveInOpen.restype = wintypes.UINT

        for fn_name in (
            "waveInPrepareHeader",
            "waveInUnprepareHeader",
            "waveInAddBuffer",
        ):
            fn = getattr(winmm, fn_name)
            fn.argtypes = [wintypes.HANDLE, ctypes.POINTER(_WAVEHDR), wintypes.UINT]
            fn.restype = wintypes.UINT

        for fn_name in ("waveInStart", "waveInStop", "waveInReset", "waveInClose"):
            fn = getattr(winmm, fn_name)
            fn.argtypes = [wintypes.HANDLE]
            fn.restype = wintypes.UINT

        self._winmm = winmm

    def device_count(self) -> int:
        if self._winmm is None:
            return 0
        return int(self._winmm.waveInGetNumDevs())

    def is_active(self) -> bool:
        with self._lock:
            return self._running

    def start(self) -> tuple[bool, str]:
        if self._winmm is None:
            return False, "winmm_unavailable"
        if self.device_count() <= 0:
            return False, "no_wavein_device"

        with self._lock:
            if self._running:
                return True, "already_running"

            fmt = _WAVEFORMATEX()
            fmt.wFormatTag = self.WAVE_FORMAT_PCM
            fmt.nChannels = self.CHANNELS
            fmt.nSamplesPerSec = self.SAMPLE_RATE
            fmt.wBitsPerSample = self.BITS_PER_SAMPLE
            fmt.nBlockAlign = (self.CHANNELS * self.BITS_PER_SAMPLE) // 8
            fmt.nAvgBytesPerSec = self.SAMPLE_RATE * fmt.nBlockAlign
            fmt.cbSize = 0

            hwi = wintypes.HANDLE()
            res = self._winmm.waveInOpen(
                ctypes.byref(hwi),
                self.WAVE_MAPPER,
                ctypes.byref(fmt),
                0,
                0,
                0,
            )
            if res != 0:
                self._last_error = f"waveInOpen_err_{res}"
                return False, self._last_error

            chunk_bytes = self.CHUNK_SAMPLES * fmt.nBlockAlign
            buffers: list[tuple[_WAVEHDR, ctypes.Array[ctypes.c_char]]] = []
            hdr_size = ctypes.sizeof(_WAVEHDR)

            for _ in range(self.NUM_BUFFERS):
                raw_buf = ctypes.create_string_buffer(chunk_bytes)
                hdr = _WAVEHDR()
                hdr.lpData = ctypes.cast(raw_buf, ctypes.POINTER(ctypes.c_char))
                hdr.dwBufferLength = chunk_bytes
                hdr.dwBytesRecorded = 0
                hdr.dwUser = 0
                hdr.dwFlags = 0
                hdr.dwLoops = 0

                if self._winmm.waveInPrepareHeader(hwi, ctypes.byref(hdr), hdr_size) != 0:
                    self._cleanup_handles(hwi, buffers)
                    return False, "waveInPrepareHeader_failed"
                if self._winmm.waveInAddBuffer(hwi, ctypes.byref(hdr), hdr_size) != 0:
                    self._cleanup_handles(hwi, buffers)
                    return False, "waveInAddBuffer_failed"
                buffers.append((hdr, raw_buf))

            if self._winmm.waveInStart(hwi) != 0:
                self._cleanup_handles(hwi, buffers)
                return False, "waveInStart_failed"

            self._hwi = hwi
            self._buffers = buffers
            self._ring_pcm.clear()
            self._latest_level = 8
            self._latest_bars = [8] * 16
            self._running = True
            self._last_error = ""
            self._thread = threading.Thread(
                target=self._capture_loop, name="orbyt-mic-loop", daemon=True
            )
            self._thread.start()
            return True, "started:winmm"

    def _cleanup_handles(
        self,
        hwi: wintypes.HANDLE,
        buffers: list[tuple[_WAVEHDR, ctypes.Array[ctypes.c_char]]],
    ) -> None:
        if not hwi or not hwi.value:
            return
        try:
            self._winmm.waveInReset(hwi)
        except Exception:
            pass
        hdr_size = ctypes.sizeof(_WAVEHDR)
        for hdr, _ in buffers:
            try:
                self._winmm.waveInUnprepareHeader(hwi, ctypes.byref(hdr), hdr_size)
            except Exception:
                pass
        try:
            self._winmm.waveInClose(hwi)
        except Exception:
            pass

    def _capture_loop(self) -> None:
        hdr_size = ctypes.sizeof(_WAVEHDR)
        while True:
            with self._lock:
                if not self._running:
                    break
                hwi = self._hwi
                buffers = self._buffers

            got_any = False
            for hdr, raw_buf in buffers:
                if hdr.dwFlags & self.WHDR_DONE:
                    got_any = True
                    rec = int(hdr.dwBytesRecorded)
                    if rec > 0:
                        pcm = bytes(raw_buf.raw[:rec])
                        self._process_pcm_chunk(pcm)

                    with self._lock:
                        still_running = self._running
                    if still_running:
                        hdr.dwFlags &= ~self.WHDR_DONE
                        hdr.dwBytesRecorded = 0
                        self._winmm.waveInAddBuffer(hwi, ctypes.byref(hdr), hdr_size)

            time.sleep(0.01 if not got_any else 0.005)

    def _process_pcm_chunk(self, pcm: bytes) -> None:
        if len(pcm) < 4:
            return

        if np is not None:
            raw = np.frombuffer(pcm, dtype=np.int16).astype(np.float32)
            if self.CHANNELS > 1 and len(raw) >= self.CHANNELS:
                frames = (len(raw) // self.CHANNELS) * self.CHANNELS
                samples = raw[:frames].reshape(-1, self.CHANNELS).mean(axis=1)
            else:
                samples = raw
            # Quitar offset DC de los preamplificadores del portátil antes de medir RMS.
            samples = samples - float(np.mean(samples))
            rms = float(np.sqrt(np.mean(samples * samples)))
            norm = rms / 32768.0
            db = 20.0 * math.log10(max(norm, 1e-5))
            # Mapear [-78 dBFS .. -18 dBFS] -> [6 .. 100]
            level = int(max(6, min(100, round((db + 78.0) * (94.0 / 60.0)))))

            # Espectro de 16 bandas sobre frecuencias vocales/ambientales (~40 Hz - 6.4 kHz).
            win = np.hanning(len(samples))
            spec = np.abs(np.fft.rfft(samples * win))
            usable = max(32, min(len(spec), 320))
            bars: list[int] = []
            edges = np.geomspace(2, usable, 17).astype(int)
            for idx in range(16):
                lo = int(edges[idx])
                hi = max(lo + 1, int(edges[idx + 1]))
                band_mag = float(np.mean(spec[lo:hi])) / max(1.0, len(samples) * 0.25)
                band_db = 20.0 * math.log10(max(band_mag / 32768.0, 1e-5))
                bar = int(max(6, min(100, round((band_db + 88.0) * (94.0 / 60.0)))))
                bars.append(bar)
        else:
            count = len(pcm) // 2
            vals = struct.unpack(f"<{count}h", pcm[: count * 2])
            mean_v = sum(vals) / max(1, count)
            rms = math.sqrt(sum((v - mean_v) ** 2 for v in vals) / max(1, count))
            db = 20.0 * math.log10(max(rms / 32768.0, 1e-5))
            level = int(max(4, min(100, round((db + 60.0) * (96.0 / 48.0)))))
            step = max(1, count // 16)
            bars = []
            for idx in range(16):
                sl = vals[idx * step : (idx + 1) * step] or [0]
                peak = max(abs(x - mean_v) for x in sl) / 32768.0
                bdb = 20.0 * math.log10(max(peak, 1e-5))
                bars.append(int(max(5, min(100, round((bdb + 58.0) * (95.0 / 48.0))))))

        with self._lock:
            self._ring_pcm.append(pcm)
            self._latest_level = level
            # Smooth falloff on meter bars for visual readability.
            self._latest_bars = [
                max(new_b, (old_b * 2) // 3)
                for new_b, old_b in zip(bars, self._latest_bars)
            ]

    def stop(self) -> None:
        thread_to_join = None
        with self._lock:
            if not self._running and (not self._hwi or not self._hwi.value):
                return
            self._running = False
            thread_to_join = self._thread
            self._thread = None
            hwi = self._hwi
            buffers = self._buffers
            self._hwi = wintypes.HANDLE()
            self._buffers = []

        if thread_to_join is not None and thread_to_join.is_alive():
            thread_to_join.join(timeout=0.5)
        self._cleanup_handles(hwi, buffers)
        with self._lock:
            self._latest_level = 0
            self._latest_bars = [8] * 16

    def get_level_payload(self) -> str:
        with self._lock:
            if not self._running:
                return "0," + ",".join(["8"] * 16)
            return str(self._latest_level) + "," + ",".join(str(b) for b in self._latest_bars)

    def record_wav(self, seconds: float = 1.2) -> bytes | None:
        sec = max(0.3, min(4.0, seconds))
        started_here = False
        if not self.is_active():
            ok, _ = self.start()
            if not ok:
                return None
            started_here = True

        target_bytes = int(
            self.SAMPLE_RATE * self.CHANNELS * (self.BITS_PER_SAMPLE // 8) * sec
        )
        with self._lock:
            buffered = sum(len(chunk) for chunk in self._ring_pcm)

        if started_here or buffered < target_bytes // 2:
            deadline = time.monotonic() + sec
            while time.monotonic() < deadline:
                time.sleep(0.05)

        with self._lock:
            pcm_all = b"".join(self._ring_pcm)

        if started_here:
            self.stop()

        if not pcm_all:
            return None

        if len(pcm_all) > target_bytes:
            pcm_all = pcm_all[-target_bytes:]

        return self._encode_wav_pcm16(pcm_all)

    def _encode_wav_pcm16(self, pcm: bytes) -> bytes:
        byte_rate = self.SAMPLE_RATE * self.CHANNELS * (self.BITS_PER_SAMPLE // 8)
        block_align = self.CHANNELS * (self.BITS_PER_SAMPLE // 8)
        data_size = len(pcm)
        riff_size = 36 + data_size
        header = struct.pack(
            "<4sI4s4sIHHIIHH4sI",
            b"RIFF",
            riff_size,
            b"WAVE",
            b"fmt ",
            16,
            self.WAVE_FORMAT_PCM,
            self.CHANNELS,
            self.SAMPLE_RATE,
            byte_rate,
            block_align,
            self.BITS_PER_SAMPLE,
            b"data",
            data_size,
        )
        return header + pcm


FIREBASE_RTDB_BASE = "https://erikai-a56bf-default-rtdb.europe-west1.firebasedatabase.app"
def _ffmpeg_exe() -> str | None:
    """ffmpeg binary: PATH first, then the one bundled with imageio-ffmpeg."""
    import shutil
    exe = shutil.which("ffmpeg")
    if exe:
        return exe
    try:
        import imageio_ffmpeg  # type: ignore
        return imageio_ffmpeg.get_ffmpeg_exe()
    except Exception:
        return None


FFMPEG = _ffmpeg_exe()
UA_DESKTOP = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36"


def _extract_yt_id(url: str) -> str | None:
    p = urlparse(url)
    host = (p.hostname or "").lower()
    if "youtu.be" in host:
        vid = p.path.strip("/").split("/")[0]
        return vid or None
    if "youtube.com" in host:
        qs = parse_qs(p.query)
        if "v" in qs and qs["v"]:
            return qs["v"][0]
        m = re.search(r"/(?:embed|shorts)/([A-Za-z0-9_-]{6,20})", p.path)
        if m:
            return m.group(1)
    return None


def _resolve_video_stream(raw_url: str) -> tuple[str, str]:
    """Returns (direct media URL, title). YouTube pages are resolved with yt-dlp when it is
    installed, else from the watch page's progressive formats; an empty URL means no stream."""
    vid = _extract_yt_id(raw_url)
    if not vid:
        return raw_url, raw_url.rsplit("/", 1)[-1][:60]
    title = f"YouTube ({vid})"
    try:
        import yt_dlp  # type: ignore
        opts = {"quiet": True, "no_warnings": True, "format": "best[ext=mp4][height<=480]/best[height<=480]/best", "noplaylist": True}
        with yt_dlp.YoutubeDL(opts) as ydl:
            info = ydl.extract_info(f"https://www.youtube.com/watch?v={vid}", download=False)
            if info and info.get("url"):
                return info["url"], info.get("title") or title
    except Exception:
        pass
    try:
        req = urllib.request.Request(f"https://www.youtube.com/watch?v={vid}", headers={"User-Agent": UA_DESKTOP})
        with urllib.request.urlopen(req, timeout=6.0) as resp:
            html = resp.read(1_500_000).decode("utf-8", errors="replace")
        tm = re.search(r'"title":"([^"]{1,90})"', html)
        if tm:
            title = tm.group(1).replace("\\u0026", "&")
        for um in re.finditer(r'"url":"(https:[^"]+)"', html):
            cand = um.group(1).replace("\\u0026", "&").replace("\\/", "/")
            if "mime=video%2Fmp4" in cand or "mime=video/mp4" in cand:
                return cand, title
    except Exception:
        pass
    return "", title


class VideoSession:
    """Decodes a real video with ffmpeg (HTTP(S), HLS, local files) into fixed-size frames
    paced at real time. Pause / seek restart the decoder at the requested position."""

    FPS = 8

    def __init__(self, sid: str, source_url: str, title: str, w: int, h: int) -> None:
        self.id = sid
        self.source_url = source_url
        self.title = title
        self.w = max(120, min(640, w)) // 2 * 2
        self.h = max(80, min(360, h)) // 2 * 2
        self.lock = threading.Lock()
        self.playing = True
        self.dur_ms = 0
        self.pos_ms = 0
        self.error = ""
        self.last_access = time.monotonic()
        self._stop = False
        self._restart = threading.Event()
        self._latest_png: bytes | None = None
        self._proc = None
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def _encode_rgb(self, raw: bytes) -> bytes:
        if Image is not None:
            img = Image.frombytes("RGB", (self.w, self.h), raw)
            buf = io.BytesIO()
            img.save(buf, format="PNG", compress_level=3)
            return buf.getvalue()
        arr = np.frombuffer(raw, dtype=np.uint8).reshape(self.h, self.w, 3)
        ok, enc = cv2.imencode(".png", cv2.cvtColor(arr, cv2.COLOR_RGB2BGR))
        return bytes(enc) if ok else b""

    def _spawn(self, start_ms: int):
        import subprocess
        vf = (
            f"fps={self.FPS},scale={self.w}:{self.h}:force_original_aspect_ratio=decrease,"
            f"pad={self.w}:{self.h}:(ow-iw)/2:(oh-ih)/2:black"
        )
        args = [FFMPEG, "-hide_banner", "-loglevel", "info", "-nostdin"]
        if self.source_url.startswith("http"):
            args += ["-user_agent", UA_DESKTOP, "-reconnect", "1", "-reconnect_streamed", "1"]
        if start_ms > 0:
            args += ["-ss", f"{start_ms / 1000.0:.3f}"]
        args += ["-i", self.source_url, "-an", "-vf", vf, "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]
        flags = 0x08000000 if os.name == "nt" else 0  # CREATE_NO_WINDOW
        proc = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=flags)

        def read_err() -> None:
            tail = []
            for line in iter(proc.stderr.readline, b""):
                txt = line.decode("utf-8", errors="replace").strip()
                m = re.search(r"Duration: (\d+):(\d+):(\d+(?:\.\d+)?)", txt)
                if m:
                    ms = int((int(m.group(1)) * 3600 + int(m.group(2)) * 60 + float(m.group(3))) * 1000)
                    with self.lock:
                        if ms > 0:
                            self.dur_ms = ms
                tail = (tail + [txt])[-4:]
            if proc.poll() not in (None, 0):
                with self.lock:
                    if self._latest_png is None:
                        self.error = (tail[-1] if tail else "ffmpeg error")[:160]

        threading.Thread(target=read_err, daemon=True).start()
        return proc

    def _kill(self) -> None:
        p = self._proc
        self._proc = None
        if p is not None:
            try:
                p.kill()
            except Exception:
                pass

    def restart(self) -> None:
        self._restart.set()

    def _run(self) -> None:
        if not self.source_url:
            with self.lock:
                self.error = "No se encontró un stream de vídeo reproducible"
            return
        if FFMPEG is None:
            with self.lock:
                self.error = "ffmpeg no está instalado en el equipo anfitrión"
            return
        frame_bytes = self.w * self.h * 3
        while not self._stop:
            if time.monotonic() - self.last_access > 120.0:
                break
            with self.lock:
                playing = self.playing
                start = self.pos_ms
            need_first = self._latest_png is None
            if not playing and not need_first:
                self._restart.wait(0.25)
                self._restart.clear()
                continue
            self._restart.clear()
            self._proc = self._spawn(start)
            t0 = time.monotonic()
            n = 0
            ended = False
            while not self._stop and not self._restart.is_set():
                raw = self._proc.stdout.read(frame_bytes) if self._proc else b""
                if len(raw) < frame_bytes:
                    ended = True
                    break
                png = self._encode_rgb(raw)
                with self.lock:
                    self._latest_png = png
                    self.pos_ms = start + int(n * 1000 / self.FPS)
                    self.error = ""
                    still_playing = self.playing
                    self.last_access_check = self.last_access
                n += 1
                if not still_playing:
                    break  # paused: keep this frame, stop decoding
                if time.monotonic() - self.last_access > 120.0:
                    self._stop = True
                    break
                # real-time pacing
                due = t0 + n / self.FPS
                delay = due - time.monotonic()
                if delay > 0:
                    time.sleep(delay)
            self._kill()
            if ended and not self._stop and not self._restart.is_set():
                with self.lock:
                    if self._latest_png is None:
                        if not self.error:
                            self.error = "No se pudo abrir el vídeo"
                        return
                    # end of video: stop at the end (like Chrome)
                    self.playing = False
                    if self.dur_ms:
                        self.pos_ms = self.dur_ms
        self._kill()


class VideoStreamManager:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._next_id = 1
        self._sessions: dict[str, VideoSession] = {}

    def open(self, raw_url: str, w: int, h: int) -> dict:
        stream_url, title = _resolve_video_stream(raw_url)
        with self._lock:
            sid = f"v{self._next_id}"
            self._next_id += 1
            if len(self._sessions) > 6:
                oldest = min(self._sessions.keys(), key=lambda k: self._sessions[k].last_access)
                self._sessions[oldest]._stop = True
                del self._sessions[oldest]
            sess = VideoSession(sid, stream_url, title, w, h)
            self._sessions[sid] = sess
        deadline = time.monotonic() + 2.5
        while time.monotonic() < deadline:
            with sess.lock:
                if sess._latest_png is not None or sess.error:
                    break
            time.sleep(0.04)
        with sess.lock:
            return {
                "id": sid,
                "w": sess.w,
                "h": sess.h,
                "error": sess.error,
                "dur_ms": sess.dur_ms,
                "pos_ms": sess.pos_ms,
                "playing": sess.playing,
                "title": sess.title,
            }

    def get_frame(self, sid: str):
        """(png, pos_ms, dur_ms, playing), "loading", an error string, or None (unknown id)."""
        with self._lock:
            sess = self._sessions.get(sid)
        if sess is None:
            return None
        with sess.lock:
            sess.last_access = time.monotonic()
            if sess._latest_png is None:
                return ("error", sess.error) if sess.error else ("loading", "")
            return sess._latest_png, sess.pos_ms, sess.dur_ms, sess.playing

    def control(self, sid: str, cmd: str, ms: int = 0) -> dict | None:
        with self._lock:
            sess = self._sessions.get(sid)
        if sess is None:
            return None
        with sess.lock:
            sess.last_access = time.monotonic()
            was = sess.playing
            if cmd == "play":
                sess.playing = True
            elif cmd == "pause":
                sess.playing = False
            elif cmd == "toggle":
                sess.playing = not sess.playing
            elif cmd == "seek":
                hi = sess.dur_ms if sess.dur_ms > 0 else max(ms, 0)
                sess.pos_ms = max(0, min(hi, ms))
            if sess.playing and not was and sess.dur_ms and sess.pos_ms >= sess.dur_ms - 200:
                sess.pos_ms = 0  # replay from the start after the end
            if cmd == "seek" or (sess.playing and not was):
                sess._latest_png = sess._latest_png  # keep showing the last frame meanwhile
                sess.restart()
            return {"id": sid, "playing": sess.playing, "pos_ms": sess.pos_ms, "dur_ms": sess.dur_ms}

    def close(self, sid: str) -> None:
        with self._lock:
            sess = self._sessions.pop(sid, None)
        if sess is not None:
            sess._stop = True

    def stop_all(self) -> None:
        with self._lock:
            vals = list(self._sessions.values())
            self._sessions.clear()
        for s in vals:
            s._stop = True


def _make_sample_mp3_bytes() -> bytes:
    """Builds a minimal ID3v2-tagged 3-second valid MPEG-1 Layer III (.mp3) buffer."""
    def _synchsafe(n: int) -> bytes:
        return bytes([
            (n >> 21) & 0x7F,
            (n >> 14) & 0x7F,
            (n >> 7) & 0x7F,
            n & 0x7F,
        ])

    def _id3_text(fid: bytes, val: str) -> bytes:
        body = b"\x03" + val.encode("utf-8")  # UTF-8 text encoding
        return fid + struct.pack(">I", len(body)) + b"\x00\x00" + body

    frames_id3 = _id3_text(b"TIT2", "Orbyt Demo Track") + _id3_text(b"TPE1", "OrbytOS")
    id3_hdr = b"ID3\x03\x00\x00" + _synchsafe(len(frames_id3)) + frames_id3

    # MPEG-1 Layer III, 128 kbps, 44100 Hz, Mono -> 417 bytes/frame (~26.122 ms/frame)
    # 115 frames ~= 3.0 seconds
    mp3_hdr = b"\xff\xfb\x90\xc4"
    mp3_frame = mp3_hdr + (b"\x00" * (417 - 4))
    return id3_hdr + (mp3_frame * 115)


class AudioPlayerManager:
    """Reproductor de audio (.mp3 / .wav) para Audiox usando winmm.dll MCI en un hilo dedicado."""

    ALIAS = "orbyt_ax"
    SND_ASYNC = 0x0001
    SND_NODEFAULT = 0x0002
    SND_MEMORY = 0x0004

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._cmd_q: queue.Queue = queue.Queue()
        self._winmm = None
        self._vol = 80
        self._title = ""
        self._playing = False
        self._paused = False
        self._pos_ms = 0
        self._dur_ms = 0
        self._temp_path = ""
        self._last_tone_buf = None
        self._stop_flag = False

        if sys.platform == "win32":
            self._setup_winmm()
        self._thread = threading.Thread(target=self._worker, name="orbyt-audio-mci", daemon=True)
        self._thread.start()

    def _setup_winmm(self) -> None:
        try:
            winmm = ctypes.WinDLL("winmm", use_last_error=True)
            winmm.mciSendStringW.argtypes = [
                wintypes.LPCWSTR,
                wintypes.LPWSTR,
                wintypes.UINT,
                wintypes.HANDLE,
            ]
            winmm.mciSendStringW.restype = wintypes.UINT
            winmm.PlaySoundW.argtypes = [wintypes.LPCVOID, wintypes.HMODULE, wintypes.DWORD]
            winmm.PlaySoundW.restype = wintypes.BOOL
            self._winmm = winmm
        except Exception:
            self._winmm = None

    def _mci(self, cmd: str) -> tuple[int, str]:
        if self._winmm is None:
            return -1, ""
        buf = ctypes.create_unicode_buffer(256)
        rc = int(self._winmm.mciSendStringW(cmd, buf, 255, 0))
        return rc, buf.value.strip()

    def _call(self, op: str, *args) -> dict:
        ev = threading.Event()
        box: dict = {}
        self._cmd_q.put((op, args, ev, box))
        ev.wait(timeout=5.0)
        return box.get("res", {"ok": False, "error": "audio_timeout"})

    def _query_mci_state_locked(self) -> None:
        if self._winmm is None or not self._temp_path:
            return
        rc_m, mode = self._mci(f"status {self.ALIAS} mode")
        if rc_m != 0:
            self._playing = False
            self._paused = False
            return
        mode_l = mode.lower()
        rc_p, pos_s = self._mci(f"status {self.ALIAS} position")
        rc_l, len_s = self._mci(f"status {self.ALIAS} length")
        if rc_p == 0 and pos_s.isdigit():
            self._pos_ms = int(pos_s)
        if rc_l == 0 and len_s.isdigit():
            self._dur_ms = max(self._dur_ms, int(len_s))
        if "playing" in mode_l:
            self._playing = True
            self._paused = False
        elif "paused" in mode_l:
            self._playing = False
            self._paused = True
        else:
            self._playing = False
            self._paused = False

    def _snapshot(self) -> dict:
        with self._lock:
            playing = self._playing
            paused = self._paused
            pos_ms = self._pos_ms
            dur_ms = self._dur_ms
            vol = self._vol
            title = self._title

        if playing:
            t = time.monotonic()
            bars = []
            for i in range(24):
                w = 0.5 + 0.35 * math.sin(t * 7.2 + i * 0.55) + 0.15 * math.cos(t * 11.3 - i * 0.9)
                bars.append(max(8, min(96, int(w * max(20, vol)))))
        else:
            bars = [6] * 24

        return {
            "ok": True,
            "playing": playing,
            "paused": paused,
            "pos_ms": pos_ms,
            "dur_ms": dur_ms,
            "vol": vol,
            "title": title,
            "bars": bars,
        }

    def _worker(self) -> None:
        while not self._stop_flag:
            try:
                item = self._cmd_q.get(timeout=0.18)
            except queue.Empty:
                with self._lock:
                    need_poll = self._playing or self._paused
                if need_poll and self._winmm is not None:
                    self._query_mci_state_locked()
                continue

            op, args, ev, box = item
            try:
                if op == "quit":
                    self._mci(f"close {self.ALIAS}")
                    self._stop_flag = True
                    box["res"] = {"ok": True}
                elif op == "play":
                    name, data, vol = args
                    self._mci(f"stop {self.ALIAS}")
                    self._mci(f"close {self.ALIAS}")
                    ext = ".wav" if data[:4] == b"RIFF" or str(name).lower().endswith(".wav") else ".mp3"
                    path = os.path.join(tempfile.gettempdir(), f"orbyt_audiox_main{ext}")
                    with open(path, "wb") as fh:
                        fh.write(data)
                    rc, _ = self._mci(f'open "{path}" type mpegvideo alias {self.ALIAS}')
                    if rc != 0:
                        rc, _ = self._mci(f'open "{path}" alias {self.ALIAS}')
                    if rc == 0:
                        self._mci(f"set {self.ALIAS} time format milliseconds")
                        vol_cl = max(0, min(100, int(vol)))
                        self._mci(f"setaudio {self.ALIAS} volume to {vol_cl * 10}")
                        rc_play, _ = self._mci(f"play {self.ALIAS} from 0")
                        rc_len, len_s = self._mci(f"status {self.ALIAS} length")
                        dur = int(len_s) if rc_len == 0 and len_s.isdigit() else 0
                        with self._lock:
                            self._temp_path = path
                            self._vol = vol_cl
                            self._title = str(name)
                            self._pos_ms = 0
                            self._dur_ms = dur
                            self._playing = rc_play == 0
                            self._paused = False
                        box["res"] = self._snapshot()
                    else:
                        with self._lock:
                            self._playing = False
                            self._paused = False
                        box["res"] = {"ok": False, "error": f"mci_open_{rc}"}
                elif op == "control":
                    cmd, val = args
                    c = str(cmd).lower()
                    if c in ("pause",):
                        self._mci(f"pause {self.ALIAS}")
                        self._query_mci_state_locked()
                    elif c in ("resume", "play"):
                        self._mci(f"play {self.ALIAS}")
                        self._query_mci_state_locked()
                    elif c == "toggle":
                        self._query_mci_state_locked()
                        if self._playing:
                            self._mci(f"pause {self.ALIAS}")
                        else:
                            self._mci(f"play {self.ALIAS}")
                        self._query_mci_state_locked()
                    elif c == "stop":
                        self._mci(f"stop {self.ALIAS}")
                        self._mci(f"seek {self.ALIAS} to start")
                        with self._lock:
                            self._playing = False
                            self._paused = False
                            self._pos_ms = 0
                    elif c == "seek":
                        ms = max(0, int(val))
                        was_playing = self._playing
                        self._mci(f"seek {self.ALIAS} to {ms}")
                        if was_playing:
                            self._mci(f"play {self.ALIAS}")
                        with self._lock:
                            self._pos_ms = ms
                        self._query_mci_state_locked()
                    elif c == "vol":
                        vol_cl = max(0, min(100, int(val)))
                        self._mci(f"setaudio {self.ALIAS} volume to {vol_cl * 10}")
                        with self._lock:
                            self._vol = vol_cl
                    box["res"] = self._snapshot()
                elif op == "status":
                    self._query_mci_state_locked()
                    box["res"] = self._snapshot()
                elif op == "tone":
                    freq, ms, vol = args
                    if self._winmm is not None:
                        wav = self._build_tone_wav(int(freq), int(ms), int(vol))
                        buf = ctypes.create_string_buffer(wav)
                        self._last_tone_buf = buf
                        self._winmm.PlaySoundW(
                            ctypes.cast(buf, wintypes.LPCVOID),
                            None,
                            self.SND_MEMORY | self.SND_ASYNC | self.SND_NODEFAULT,
                        )
                    box["res"] = {"ok": True}
            except Exception as exc:
                box["res"] = {"ok": False, "error": str(exc)}
            finally:
                ev.set()

    @staticmethod
    def _build_tone_wav(freq_hz: int, ms: int, vol_pct: int) -> bytes:
        sr = 22050
        freq = max(120, min(4000, freq_hz))
        dur = max(40, min(1800, ms))
        vol = max(5, min(100, vol_pct)) / 100.0
        n = (sr * dur) // 1000
        fade = max(1, min(n // 8, 220))
        pcm = bytearray(n * 2)
        for i in range(n):
            env = 1.0
            if i < fade:
                env = i / fade
            elif i > n - fade:
                env = (n - i) / fade
            s = int(math.sin(2.0 * math.pi * freq * i / sr) * 14000.0 * vol * env)
            struct.pack_into("<h", pcm, i * 2, s)
        data_sz = len(pcm)
        hdr = struct.pack(
            "<4sI4s4sIHHIIHH4sI",
            b"RIFF",
            36 + data_sz,
            b"WAVE",
            b"fmt ",
            16,
            1,
            1,
            sr,
            sr * 2,
            2,
            16,
            b"data",
            data_sz,
        )
        return hdr + bytes(pcm)

    def play_bytes(self, name: str, data: bytes, vol: int = 80) -> dict:
        return self._call("play", name, data, vol)

    def play_url(self, raw_url: str, vol: int = 80) -> dict:
        if not (raw_url.startswith("http://") or raw_url.startswith("https://")):
            return {"ok": False, "error": "invalid_url"}
        try:
            req = urllib.request.Request(
                raw_url,
                headers={"User-Agent": "OrbytOS-Audiox/1.0"},
            )
            with urllib.request.urlopen(req, timeout=10.0) as resp:
                data = resp.read(16 * 1024 * 1024)
            leaf = urlparse(raw_url).path.rsplit("/", 1)[-1] or "stream.mp3"
            return self.play_bytes(leaf, data, vol)
        except Exception as exc:
            return {"ok": False, "error": str(exc)}

    def control(self, cmd: str, val: int = 0) -> dict:
        return self._call("control", cmd, val)

    def status(self) -> dict:
        return self._call("status")

    def play_tone(self, freq_hz: int = 880, ms: int = 160, vol: int = 80) -> dict:
        return self._call("tone", freq_hz, ms, vol)

    def stop_all(self) -> None:
        self._call("quit")


class PhoneSession:
    """Sesión activa de emparejamiento y mirroring de un teléfono Android."""

    def __init__(self, sid: str, tok: str, pc_name: str) -> None:
        self.sid = sid
        self.tok = tok
        self.pc_name = pc_name
        self.created_at = time.monotonic()
        self.paired = False
        self.device_name = ""
        self.android_ver = ""
        self.phone_w = 1080
        self.phone_h = 2400
        self.in_home = True
        self.current_app = "OrbytLauncher"
        self.battery = -1
        self.charging = False
        self.last_seen = 0.0
        self.latest_jpeg: bytes = b""
        self.frame_seq = 0
        self.frame_w = 0
        self.frame_h = 0
        self.resized_cache: dict[tuple[int, int, int], tuple[bytes, int, int]] = {}
        self.event_cond = threading.Condition()
        self.events: collections.deque[dict] = collections.deque(maxlen=64)


class PhoneMirrorManager:
    """Gestiona emparejamiento por QR, frames del móvil y eventos de control remoto."""

    SESSION_ALPHABET = "ABCDEFGHJKMNPQRSTUVWXYZ23456789"
    CONNECTED_TIMEOUT_SEC = 6.5

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._sessions: dict[str, PhoneSession] = {}
        self._active_sid: str = ""

    def active_count(self) -> int:
        with self._lock:
            now = time.monotonic()
            return sum(
                1
                for s in self._sessions.values()
                if s.paired and (now - s.last_seen) < self.CONNECTED_TIMEOUT_SEC
            )

    def _gen_sid(self) -> str:
        for _ in range(16):
            code = "".join(secrets.choice(self.SESSION_ALPHABET) for _ in range(6))
            if code not in self._sessions:
                return code
        return "".join(secrets.choice(self.SESSION_ALPHABET) for _ in range(8))

    def get_or_create_session(self, pc_name: str, force_new: bool = False) -> dict:
        clean_pc = (pc_name or "OrbytOS").strip()[:32] or "OrbytOS"
        with self._lock:
            sess = None if force_new else self._sessions.get(self._active_sid)
            if sess is None:
                if len(self._sessions) >= 12:
                    oldest_sid = min(
                        self._sessions.keys(), key=lambda k: self._sessions[k].created_at
                    )
                    del self._sessions[oldest_sid]
                sid = self._gen_sid()
                tok = secrets.token_hex(8)
                sess = PhoneSession(sid, tok, clean_pc)
                self._sessions[sid] = sess
                self._active_sid = sid
            else:
                sess.pc_name = clean_pc

            host = detect_lan_ip()
            qr = (
                f"orbyt://pair?h={quote(host, safe='.')}"
                f"&p={BRIDGE_PORT}"
                f"&s={sess.sid}"
                f"&t={sess.tok}"
                f"&n={quote(sess.pc_name, safe='')}"
            )
            return {
                "ok": True,
                "sid": sess.sid,
                "tok": sess.tok,
                "host": host,
                "port": BRIDGE_PORT,
                "qr": qr,
                "paired": sess.paired,
                "pc_name": sess.pc_name,
            }

    def _get_authed(self, sid: str, tok: str) -> tuple[PhoneSession | None, int, str]:
        clean_sid = (sid or "").strip().upper()
        clean_tok = (tok or "").strip()
        with self._lock:
            sess = self._sessions.get(clean_sid)
        if sess is None:
            return None, 404, "unknown_session"
        if not clean_tok or not hmac.compare_digest(sess.tok, clean_tok):
            return None, 403, "invalid_token"
        return sess, 200, "ok"

    def pair(
        self,
        sid: str,
        tok: str,
        device: str,
        android_ver: str,
        pw: int,
        ph: int,
    ) -> tuple[int, dict]:
        sess, code, err = self._get_authed(sid, tok)
        if sess is None:
            return code, {"ok": False, "error": err}
        with sess.event_cond:
            sess.paired = True
            sess.device_name = (device or "Android").strip()[:48] or "Android"
            sess.android_ver = (android_ver or "").strip()[:24]
            if pw > 0 and ph > 0:
                sess.phone_w = max(240, min(4096, pw))
                sess.phone_h = max(320, min(4096, ph))
            sess.in_home = True
            sess.current_app = "OrbytLauncher"
            sess.last_seen = time.monotonic()
            sess.events.clear()
            sess.event_cond.notify_all()
        return 200, {"ok": True, "sid": sess.sid, "pc_name": sess.pc_name}

    def push_frame(
        self,
        sid: str,
        tok: str,
        jpeg_bytes: bytes,
        in_home: bool,
        current_app: str,
        battery: int,
        charging: bool,
        pw: int,
        ph: int,
    ) -> tuple[int, dict]:
        sess, code, err = self._get_authed(sid, tok)
        if sess is None:
            return code, {"ok": False, "error": err}
        if not jpeg_bytes or not jpeg_bytes.startswith(b"\xff\xd8"):
            return 400, {"ok": False, "error": "invalid_jpeg"}
        with sess.event_cond:
            sess.paired = True
            sess.latest_jpeg = jpeg_bytes
            sess.frame_seq += 1
            sess.in_home = bool(in_home)
            if current_app:
                sess.current_app = current_app[:48]
            if 0 <= battery <= 100:
                sess.battery = battery
            sess.charging = bool(charging)
            if pw > 0 and ph > 0:
                sess.phone_w = max(240, min(4096, pw))
                sess.phone_h = max(320, min(4096, ph))
            sess.last_seen = time.monotonic()
            sess.resized_cache.clear()
            seq = sess.frame_seq
        return 200, {"ok": True, "seq": seq}

    def push_state(
        self,
        sid: str,
        tok: str,
        in_home: bool | None,
        current_app: str | None,
        battery: int | None,
        charging: bool | None,
    ) -> tuple[int, dict]:
        sess, code, err = self._get_authed(sid, tok)
        if sess is None:
            return code, {"ok": False, "error": err}
        with sess.event_cond:
            if not sess.paired:
                return 409, {"ok": False, "error": "not_paired"}
            if in_home is not None:
                sess.in_home = bool(in_home)
            if current_app:
                sess.current_app = current_app[:48]
            if battery is not None and 0 <= battery <= 100:
                sess.battery = battery
            if charging is not None:
                sess.charging = bool(charging)
            sess.last_seen = time.monotonic()
        return 200, {"ok": True}

    @staticmethod
    def _resize_jpeg(raw_jpeg: bytes, max_w: int, max_h: int) -> tuple[bytes, int, int]:
        mw = max(80, min(720, max_w))
        mh = max(120, min(1080, max_h))
        if np is not None:
            arr = np.frombuffer(raw_jpeg, dtype=np.uint8)
            img = cv2.imdecode(arr, cv2.IMREAD_COLOR)
            if img is not None:
                fh, fw = img.shape[:2]
                scale = min(1.0, mw / max(1, fw), mh / max(1, fh))
                nw = max(16, int(round(fw * scale)))
                nh = max(16, int(round(fh * scale)))
                if (nw, nh) != (fw, fh):
                    interp = cv2.INTER_AREA if scale < 1.0 else cv2.INTER_LINEAR
                    img = cv2.resize(img, (nw, nh), interpolation=interp)
                ok, enc = cv2.imencode(
                    ".jpg", img, [int(cv2.IMWRITE_JPEG_QUALITY), 80]
                )
                if ok:
                    return bytes(enc), nw, nh
        if Image is not None:
            with Image.open(io.BytesIO(raw_jpeg)) as im:
                im = im.convert("RGB")
                fw, fh = im.size
                scale = min(1.0, mw / max(1, fw), mh / max(1, fh))
                nw = max(16, int(round(fw * scale)))
                nh = max(16, int(round(fh * scale)))
                if (nw, nh) != (fw, fh):
                    im = im.resize((nw, nh), Image.Resampling.BILINEAR)
                out = io.BytesIO()
                im.save(out, format="JPEG", quality=80)
                return out.getvalue(), nw, nh
        return raw_jpeg, 0, 0

    def os_poll(self, sid: str, since_seq: int, max_w: int, max_h: int) -> bytes | None:
        clean_sid = (sid or "").strip().upper()
        with self._lock:
            sess = self._sessions.get(clean_sid)
        if sess is None:
            return None

        with sess.event_cond:
            now = time.monotonic()
            connected = sess.paired and (now - sess.last_seen) < self.CONNECTED_TIMEOUT_SEC
            paired = sess.paired
            device = sess.device_name
            in_home = sess.in_home
            current_app = sess.current_app
            battery = sess.battery
            charging = sess.charging
            seq = sess.frame_seq
            pw = sess.phone_w
            ph = sess.phone_h
            raw_jpeg = sess.latest_jpeg if (paired and sess.latest_jpeg and seq != since_seq) else b""
            cached = sess.resized_cache.get((seq, max_w, max_h)) if raw_jpeg else None

        img_bytes = b""
        fw = 0
        fh = 0
        if raw_jpeg:
            if cached is not None:
                img_bytes, fw, fh = cached
            else:
                img_bytes, fw, fh = self._resize_jpeg(raw_jpeg, max_w, max_h)
                with sess.event_cond:
                    if sess.frame_seq == seq:
                        if len(sess.resized_cache) >= 4:
                            sess.resized_cache.clear()
                        sess.resized_cache[(seq, max_w, max_h)] = (img_bytes, fw, fh)

        meta = {
            "ok": True,
            "paired": paired,
            "connected": connected,
            "device": device,
            "home": in_home,
            "app": current_app,
            "bat": battery,
            "chg": charging,
            "seq": seq,
            "pw": pw,
            "ph": ph,
            "fw": fw,
            "fh": fh,
        }
        meta_bytes = json.dumps(meta, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        return b"ORPM1" + struct.pack("<HI", len(meta_bytes), len(img_bytes)) + meta_bytes + img_bytes

    def os_push_input(self, sid: str, event: dict) -> tuple[int, dict]:
        clean_sid = (sid or "").strip().upper()
        with self._lock:
            sess = self._sessions.get(clean_sid)
        if sess is None:
            return 404, {"ok": False, "error": "unknown_session"}
        with sess.event_cond:
            if not sess.paired:
                return 409, {"ok": False, "error": "not_paired"}
            sess.events.append(event)
            sess.event_cond.notify_all()
        return 200, {"ok": True}

    def os_disconnect(self, sid: str) -> tuple[int, dict]:
        clean_sid = (sid or "").strip().upper()
        with self._lock:
            sess = self._sessions.get(clean_sid)
        if sess is None:
            return 404, {"ok": False, "error": "unknown_session"}
        with sess.event_cond:
            sess.paired = False
            sess.latest_jpeg = b""
            sess.resized_cache.clear()
            sess.events.append({"type": "disconnect"})
            sess.event_cond.notify_all()
        return 200, {"ok": True}

    def phone_poll_events(self, sid: str, tok: str, wait_sec: float) -> tuple[int, dict]:
        sess, code, err = self._get_authed(sid, tok)
        if sess is None:
            return code, {"ok": False, "error": err}
        timeout = max(0.5, min(15.0, wait_sec))
        with sess.event_cond:
            sess.last_seen = time.monotonic()
            if not sess.events and sess.paired:
                sess.event_cond.wait(timeout=timeout)
                sess.last_seen = time.monotonic()
            ev_list = list(sess.events)
            sess.events.clear()
            connected = sess.paired
        return 200, {"ok": True, "connected": connected, "events": ev_list}

    def phone_disconnect(self, sid: str, tok: str) -> tuple[int, dict]:
        sess, code, err = self._get_authed(sid, tok)
        if sess is None:
            return code, {"ok": False, "error": err}
        with sess.event_cond:
            sess.paired = False
            sess.latest_jpeg = b""
            sess.resized_cache.clear()
            sess.events.clear()
            sess.event_cond.notify_all()
        return 200, {"ok": True}


CAMERA = CameraManager()
MICRO = MicroManager()
VIDEOS = VideoStreamManager()
AUDIO = AudioPlayerManager()
PHONE = PhoneMirrorManager()


class _ReusableThreadingHTTPServer(ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True


class OrbytBridgeHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args) -> None:  # noqa: A002
        ts = time.strftime("%H:%M:%S")
        print(f"[{ts}] {self.address_string()} {format % args}", flush=True)

    def _is_local_client(self) -> bool:
        ip = (self.client_address[0] or "").strip()
        if ip.startswith("::ffff:"):
            ip = ip[7:]
        return ip in _get_own_local_ips()

    def _send_bytes(
        self, code: int, content_type: str, data: bytes
    ) -> None:
        try:
            self.send_response(code)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(data)
        except (BrokenPipeError, ConnectionAbortedError, ConnectionResetError):
            pass
        self.close_connection = True

    def _send_json(self, code: int, obj: dict) -> None:
        self._send_bytes(
            code,
            "application/json; charset=utf-8",
            json.dumps(obj, ensure_ascii=False).encode("utf-8"),
        )

    def _read_json(self, body: bytes) -> dict | None:
        if not body:
            return {}
        try:
            obj = json.loads(body.decode("utf-8", errors="replace"))
            return obj if isinstance(obj, dict) else None
        except Exception:
            return None

    def _proxy_firebase(self, method: str, rel_path: str, body: bytes | None) -> None:
        clean = unquote(rel_path).strip("/")
        if not clean.startswith("rooms/") or ".." in clean or "?" in clean or "#" in clean:
            self._send_bytes(400, "text/plain; charset=utf-8", b"invalid_firebase_path\n")
            return
        url = f"{FIREBASE_RTDB_BASE}/{clean}.json"
        headers = {"Accept": "application/json"}
        if body is not None:
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(url, data=body, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=4.5) as resp:
                data = resp.read(256 * 1024)
                self._send_bytes(resp.status, "application/json; charset=utf-8", data)
        except urllib.error.HTTPError as e:
            err_body = e.read(16 * 1024)
            self._send_bytes(e.code, "application/json; charset=utf-8", err_body)
        except Exception as exc:
            self._send_bytes(502, "text/plain; charset=utf-8", f"firebase_err: {exc}\n".encode("utf-8"))

    def _read_body(self, max_bytes: int = 512 * 1024) -> bytes:
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = 0
        if length <= 0 or length > max_bytes:
            return b""
        return self.rfile.read(length)

    def _handle_body_method(self, method: str) -> None:
        parsed = urlparse(self.path)
        path = parsed.path.rstrip("/") or "/"
        qs = parse_qs(parsed.query)
        limit = 512 * 1024
        if method == "POST" and path == "/audio/play":
            limit = 16 * 1024 * 1024
        elif method == "POST" and path == "/phone/frame":
            limit = 2 * 1024 * 1024
        body = self._read_body(limit)

        if path in ("/phone/pair", "/phone/frame", "/phone/state", "/phone/disconnect"):
            if method != "POST":
                self._send_json(405, {"ok": False, "error": "method_not_allowed"})
                return
            if path == "/phone/frame":
                sid = (qs.get("sid", [""])[0] or self.headers.get("X-Phone-Sid", "")).strip()
                tok = (qs.get("tok", [""])[0] or self.headers.get("X-Phone-Token", "")).strip()
                in_home = qs.get("home", ["1"])[0] != "0"
                current_app = unquote(qs.get("app", ["OrbytLauncher"])[0])
                try:
                    bat = int(qs.get("bat", ["-1"])[0])
                except ValueError:
                    bat = -1
                chg = qs.get("chg", ["0"])[0] == "1"
                try:
                    pw = int(qs.get("w", ["0"])[0])
                    ph = int(qs.get("h", ["0"])[0])
                except ValueError:
                    pw, ph = 0, 0
                code, res = PHONE.push_frame(sid, tok, body, in_home, current_app, bat, chg, pw, ph)
                self._send_json(code, res)
                return

            obj = self._read_json(body)
            if obj is None:
                self._send_json(400, {"ok": False, "error": "invalid_json"})
                return
            sid = str(obj.get("sid", qs.get("sid", [""])[0]))
            tok = str(obj.get("tok", qs.get("tok", [""])[0]))
            if path == "/phone/pair":
                device = str(obj.get("device", "Android"))
                android_ver = str(obj.get("android", ""))
                try:
                    pw = int(obj.get("w", 1080) or 1080)
                    ph = int(obj.get("h", 2400) or 2400)
                except (TypeError, ValueError):
                    pw, ph = 1080, 2400
                code, res = PHONE.pair(sid, tok, device, android_ver, pw, ph)
                self._send_json(code, res)
                return
            if path == "/phone/state":
                in_home = obj.get("home") if "home" in obj else None
                current_app = str(obj.get("app")) if "app" in obj else None
                bat = None
                if "bat" in obj:
                    try:
                        bat = int(obj["bat"])
                    except (TypeError, ValueError):
                        bat = None
                chg = bool(obj["chg"]) if "chg" in obj else None
                code, res = PHONE.push_state(sid, tok, in_home, current_app, bat, chg)
                self._send_json(code, res)
                return
            if path == "/phone/disconnect":
                code, res = PHONE.phone_disconnect(sid, tok)
                self._send_json(code, res)
                return

        if not self._is_local_client():
            self._send_bytes(403, "text/plain; charset=utf-8", b"forbidden_non_local\n")
            return

        if method == "POST" and path == "/phone/os/input":
            obj = self._read_json(body)
            if obj is None:
                self._send_json(400, {"ok": False, "error": "invalid_json"})
                return
            sid = qs.get("sid", [""])[0] or str(obj.get("sid", ""))
            code, res = PHONE.os_push_input(sid, obj)
            self._send_json(code, res)
            return

        if method == "POST" and path == "/phone/os/disconnect":
            obj = self._read_json(body) or {}
            sid = qs.get("sid", [""])[0] or str(obj.get("sid", ""))
            code, res = PHONE.os_disconnect(sid)
            self._send_json(code, res)
            return

        if path == "/firebase":
            fb_path = qs.get("path", [""])[0]
            self._proxy_firebase(method, fb_path, body if body else None)
            return
        if method == "POST" and path == "/audio/play":
            name = unquote(qs.get("name", ["track.mp3"])[0])
            try:
                vol = int(qs.get("vol", ["80"])[0])
            except ValueError:
                vol = 80
            if not body:
                self._send_bytes(400, "application/json; charset=utf-8", b'{"ok":false,"error":"empty_body"}')
                return
            res = AUDIO.play_bytes(name, body, vol)
            code = 200 if res.get("ok") else 422
            self._send_bytes(code, "application/json; charset=utf-8", json.dumps(res).encode("utf-8"))
            return
        self._send_bytes(404, "text/plain", b"not_found\n")

    def do_POST(self) -> None:  # noqa: N802
        self._handle_body_method("POST")

    def do_PUT(self) -> None:  # noqa: N802
        self._handle_body_method("PUT")

    def do_PATCH(self) -> None:  # noqa: N802
        self._handle_body_method("PATCH")

    def do_DELETE(self) -> None:  # noqa: N802
        self._handle_body_method("DELETE")

    def do_GET(self) -> None:  # noqa: N802
        parsed = urlparse(self.path)
        path = parsed.path.rstrip("/") or "/"
        qs = parse_qs(parsed.query)

        if path == "/ping":
            cam = 1 if CAMERA.is_active() else 0
            mic = MICRO.device_count()
            phones = PHONE.active_count()
            lan = detect_lan_ip()
            body = f"ORBYT_MEDIA_OK cam_active={cam} mic_devs={mic} audio=1 phones={phones} lan={lan}\n".encode("utf-8")
            self._send_bytes(200, "text/plain; charset=utf-8", body)
            return

        if path == "/phone/events":
            sid = qs.get("sid", [""])[0]
            tok = qs.get("tok", [""])[0]
            try:
                wait_sec = float(qs.get("wait", ["10"])[0])
            except ValueError:
                wait_sec = 10.0
            code, res = PHONE.phone_poll_events(sid, tok, wait_sec)
            self._send_json(code, res)
            return

        if not self._is_local_client():
            self._send_bytes(403, "text/plain; charset=utf-8", b"forbidden_non_local\n")
            return

        if path == "/phone/os/session":
            pc_name = unquote(qs.get("pc", ["OrbytOS"])[0])
            force_new = qs.get("new", ["0"])[0] == "1"
            info = PHONE.get_or_create_session(pc_name, force_new=force_new)
            self._send_json(200, info)
            return

        if path == "/phone/os/poll":
            sid = qs.get("sid", [""])[0]
            try:
                since_seq = int(qs.get("since", ["0"])[0])
                w = int(qs.get("w", ["320"])[0])
                h = int(qs.get("h", ["560"])[0])
            except ValueError:
                since_seq, w, h = 0, 320, 560
            pkt = PHONE.os_poll(sid, since_seq, w, h)
            if pkt is None:
                self._send_json(404, {"ok": False, "error": "unknown_session"})
                return
            self._send_bytes(200, "application/octet-stream", pkt)
            return

        if path == "/firebase":
            fb_path = qs.get("path", [""])[0]
            self._proxy_firebase("GET", fb_path, None)
            return

        if path == "/camera/frame_png_b64":
            try:
                w = int(qs.get("w", ["160"])[0])
                h = int(qs.get("h", ["120"])[0])
            except ValueError:
                w, h = 160, 120
            png = CAMERA.get_frame_png_or_synth(w, h)
            if not png:
                self._send_bytes(503, "text/plain", b"camera_not_active\n")
                return
            b64 = base64.b64encode(png)
            self._send_bytes(200, "text/plain; charset=ascii", b64)
            return

        if path == "/video/open":
            vurl = qs.get("url", [""])[0]
            try:
                w = int(qs.get("w", ["480"])[0])
                h = int(qs.get("h", ["270"])[0])
            except ValueError:
                w, h = 480, 270
            info = VIDEOS.open(vurl, w, h)
            self._send_bytes(200, "application/json; charset=utf-8", json.dumps(info, ensure_ascii=False).encode("utf-8"))
            return

        if path == "/video/frame":
            sid = qs.get("id", [""])[0]
            res = VIDEOS.get_frame(sid)
            if res is None or len(res) == 2:
                self._send_bytes(404, "text/plain", b"video_not_found\n")
                return
            png, _, _, _ = res
            self._send_bytes(200, "image/png", png)
            return

        if path == "/video/frame_pkt":
            sid = qs.get("id", [""])[0]
            res = VIDEOS.get_frame(sid)
            if res is None:
                self._send_bytes(404, "text/plain", b"video_not_found\n")
                return
            if len(res) == 2:
                kind, msg = res
                code = 202 if kind == "loading" else 500
                self._send_bytes(code, "text/plain; charset=utf-8", (msg or kind).encode("utf-8"))
                return
            png, pos_ms, dur_ms, playing = res
            hdr = b"OVID" + struct.pack("<QQBxxx", pos_ms, dur_ms, 1 if playing else 0)
            self._send_bytes(200, "application/octet-stream", hdr + png)
            return

        if path == "/video/control":
            sid = qs.get("id", [""])[0]
            cmd = qs.get("cmd", ["toggle"])[0]
            try:
                ms = int(qs.get("ms", ["0"])[0])
            except ValueError:
                ms = 0
            st = VIDEOS.control(sid, cmd, ms)
            if st is None:
                self._send_bytes(404, "text/plain", b"video_not_found\n")
                return
            self._send_bytes(200, "application/json; charset=utf-8", json.dumps(st).encode("utf-8"))
            return

        if path == "/video/close":
            VIDEOS.close(qs.get("id", [""])[0])
            self._send_bytes(200, "text/plain", b"closed\n")
            return

        if path == "/audio/sample.mp3":
            self._send_bytes(200, "audio/mpeg", _make_sample_mp3_bytes())
            return

        if path == "/audio/play_url":
            aurl = unquote(qs.get("url", [""])[0])
            try:
                vol = int(qs.get("vol", ["80"])[0])
            except ValueError:
                vol = 80
            res = AUDIO.play_url(aurl, vol)
            code = 200 if res.get("ok") else 422
            self._send_bytes(code, "application/json; charset=utf-8", json.dumps(res).encode("utf-8"))
            return

        if path == "/audio/control":
            cmd = qs.get("cmd", ["toggle"])[0]
            try:
                val = int(qs.get("val", ["0"])[0])
            except ValueError:
                val = 0
            res = AUDIO.control(cmd, val)
            self._send_bytes(200, "application/json; charset=utf-8", json.dumps(res).encode("utf-8"))
            return

        if path == "/audio/status":
            res = AUDIO.status()
            self._send_bytes(200, "application/json; charset=utf-8", json.dumps(res).encode("utf-8"))
            return

        if path == "/audio/tone":
            try:
                freq = int(qs.get("freq", ["880"])[0])
                ms = int(qs.get("ms", ["160"])[0])
                vol = int(qs.get("vol", ["80"])[0])
            except ValueError:
                freq, ms, vol = 880, 160, 80
            res = AUDIO.play_tone(freq, ms, vol)
            self._send_bytes(200, "application/json; charset=utf-8", json.dumps(res).encode("utf-8"))
            return

        if path == "/camera/start":
            ok, msg = CAMERA.start()
            code = 200 if ok else 503
            self._send_bytes(code, "text/plain; charset=utf-8", (msg + "\n").encode("utf-8"))
            return

        if path == "/camera/stop":
            CAMERA.stop()
            self._send_bytes(200, "text/plain; charset=utf-8", b"stopped\n")
            return

        if path == "/camera/frame":
            try:
                w = int(qs.get("w", ["128"])[0])
                h = int(qs.get("h", ["96"])[0])
            except ValueError:
                w, h = 128, 96
            raw = CAMERA.get_frame_raw(w, h)
            if raw is None:
                if CAMERA.is_active():
                    self._send_bytes(202, "text/plain", b"warming_up\n")
                else:
                    self._send_bytes(503, "text/plain", b"camera_not_active\n")
                return
            self._send_bytes(200, "application/octet-stream", raw)
            return

        if path in ("/camera/frame_jpg", "/camera/frame_jpg_b64"):
            try:
                w = int(qs.get("w", ["640"])[0])
                h = int(qs.get("h", ["480"])[0])
                q = int(qs.get("q", ["90"])[0])
            except ValueError:
                w, h, q = 640, 480, 90
            jpg = CAMERA.get_frame_jpeg(w, h, q)
            if jpg is None:
                if CAMERA.is_active():
                    self._send_bytes(202, "text/plain", b"warming_up\n")
                else:
                    self._send_bytes(503, "text/plain", b"camera_not_active\n")
                return
            if path.endswith("_b64"):
                self._send_bytes(200, "text/plain; charset=ascii", base64.b64encode(jpg))
            else:
                self._send_bytes(200, "image/jpeg", jpg)
            return

        if path == "/camera/info":
            cw, ch = CAMERA.resolution()
            self._send_bytes(200, "text/plain", f"{cw}x{ch}\n".encode())
            return

        if path == "/camera/capture":
            try:
                w = int(qs.get("w", ["320"])[0])
                h = int(qs.get("h", ["240"])[0])
            except ValueError:
                w, h = 320, 240
            png = CAMERA.capture_png(w, h)
            if png is None:
                self._send_bytes(503, "text/plain", b"camera_capture_failed\n")
                return
            self._send_bytes(200, "image/png", png)
            return

        if path == "/mic/start":
            ok, msg = MICRO.start()
            code = 200 if ok else 503
            self._send_bytes(code, "text/plain; charset=utf-8", (msg + "\n").encode("utf-8"))
            return

        if path == "/mic/stop":
            MICRO.stop()
            self._send_bytes(200, "text/plain; charset=utf-8", b"stopped\n")
            return

        if path == "/mic/level":
            if not MICRO.is_active():
                self._send_bytes(503, "text/plain", b"mic_not_active\n")
                return
            payload = MICRO.get_level_payload().encode("ascii")
            self._send_bytes(200, "text/plain; charset=ascii", payload)
            return

        if path == "/mic/record":
            try:
                sec = float(qs.get("sec", ["1.2"])[0])
            except ValueError:
                sec = 1.2
            wav = MICRO.record_wav(sec)
            if wav is None:
                self._send_bytes(503, "text/plain", b"mic_record_failed\n")
                return
            self._send_bytes(200, "audio/wav", wav)
            return

        self._send_bytes(404, "text/plain", b"not_found\n")


def main() -> int:
    server = _ReusableThreadingHTTPServer((BRIDGE_HOST, BRIDGE_PORT), OrbytBridgeHandler)
    lan_ip = detect_lan_ip()
    print(
        f"[OrbytBridge] Escuchando en http://{BRIDGE_HOST}:{BRIDGE_PORT} "
        f"(LAN móvil: http://{lan_ip}:{BRIDGE_PORT} | VirtualBox: http://10.0.2.2:{BRIDGE_PORT}) "
        f"| mic_devs={MICRO.device_count()}",
        flush=True,
    )

    def _shutdown(_signum=None, _frame=None) -> None:
        print("\n[OrbytBridge] Deteniendo dispositivos y cerrando...", flush=True)
        CAMERA.stop()
        MICRO.stop()
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGINT, _shutdown)
    signal.signal(signal.SIGTERM, _shutdown)

    try:
        server.serve_forever(poll_interval=0.25)
    finally:
        VIDEOS.stop_all()
        AUDIO.stop_all()
        CAMERA.stop()
        MICRO.stop()
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
