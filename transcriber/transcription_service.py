# interlude/transcriber/transcription_service.py
from __future__ import annotations

import os
import shutil
import tempfile
import threading
import time
from typing import Dict, Any

import pydantic
from fastapi import FastAPI, HTTPException

WHISPER_MODEL_NAME = os.environ.get("WHISPER_MODEL", "small").strip() or "small"
IDLE_TIMEOUT_SECS = int(os.environ.get("MODEL_IDLE_TIMEOUT_SECS", "900").strip() or "900")

app = FastAPI(title="interlude-transcriber", version="0.1")

_whisper_holder: list = []
_whisper_last_used: float = 0.0
_whisper_lock = threading.Lock()


def _load_whisper_model():
    device = os.environ.get("EMBEDDER_DEVICE", "cpu").strip().lower() or "cpu"
    try:
        import torch
        if device == "mps" and not torch.backends.mps.is_available():
            device = "cpu"
    except Exception:
        device = "cpu"
    import whisper as _whisper
    print(f"[transcriber] loading Whisper model '{WHISPER_MODEL_NAME}' on device '{device}'")
    return _whisper.load_model(WHISPER_MODEL_NAME, device=device)


def _get_whisper_model():
    global _whisper_last_used
    with _whisper_lock:
        if not _whisper_holder:
            _whisper_holder.append(_load_whisper_model())
        _whisper_last_used = time.time()
        return _whisper_holder[0]


def _whisper_watchdog() -> None:
    while True:
        time.sleep(60)
        with _whisper_lock:
            if _whisper_holder and time.time() - _whisper_last_used > IDLE_TIMEOUT_SECS:
                print("[transcriber] idle timeout reached, unloading Whisper model")
                _whisper_holder.clear()


threading.Thread(target=_whisper_watchdog, daemon=True).start()


def _format_lrc(segments) -> str:
    lines = []
    for seg in segments:
        start = seg["start"]
        minutes = int(start // 60)
        seconds = start % 60
        text = seg["text"].strip()
        if text:
            lines.append(f"[{minutes:02d}:{seconds:05.2f}] {text}")
    return "\n".join(lines)


@app.get("/health")
def health() -> Dict[str, str]:
    return {"status": "ok"}


class TranscribeRequest(pydantic.BaseModel):
    audio_path: str


@app.post("/v1/transcribe")
def transcribe(req: TranscribeRequest) -> Dict[str, Any]:
    # Plain `def`, not `async def`: everything below blocks (file copy, Whisper), and
    # FastAPI runs sync handlers in its threadpool. As a coroutine it ran on the event
    # loop, where one open() that never returned froze the whole service, /health too.
    audio_path = req.audio_path
    if not os.path.exists(audio_path):
        raise HTTPException(status_code=404, detail=f"Audio file not found: {audio_path}")

    suffix = os.path.splitext(audio_path)[1] or ".mp3"
    tmp_path = None
    try:
        with tempfile.NamedTemporaryFile(suffix=suffix, delete=False) as tmp:
            tmp_path = tmp.name
        shutil.copy2(audio_path, tmp_path)
        t0 = time.time()
        model = _get_whisper_model()
        result = model.transcribe(tmp_path, verbose=False)
        segments = result.get("segments", [])
        lrc = _format_lrc(segments)
        elapsed = time.time() - t0
        print(f"[transcriber] transcribe: path={audio_path} segments={len(segments)} elapsed={elapsed:.1f}s")
        return {"lrc": lrc}
    except Exception as e:
        raise HTTPException(status_code=500, detail=str(e))
    finally:
        if tmp_path and os.path.exists(tmp_path):
            os.unlink(tmp_path)
