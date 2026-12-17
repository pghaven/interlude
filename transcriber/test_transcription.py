import inspect

from fastapi.testclient import TestClient

from transcription_service import _format_lrc, app, transcribe


def test_transcribe_handler_runs_off_the_event_loop():
    # The handler does blocking file I/O and Whisper inference. As `async def` it ran on
    # the event loop, so one open() that never returned (an NFS path from launchd) froze
    # every request, /health included. A plain `def` is run in FastAPI's threadpool.
    assert not inspect.iscoroutinefunction(transcribe)


def test_format_lrc_basic():
    segments = [
        {"start": 0.0, "text": " Hello world"},
        {"start": 4.12, "text": "  Today we talk"},
    ]
    result = _format_lrc(segments)
    assert result == "[00:00.00] Hello world\n[00:04.12] Today we talk"


def test_format_lrc_minutes():
    segments = [{"start": 90.5, "text": "Past one minute"}]
    result = _format_lrc(segments)
    assert result == "[01:30.50] Past one minute"


def test_format_lrc_skips_empty():
    segments = [
        {"start": 0.0, "text": "   "},
        {"start": 1.0, "text": "Hello"},
    ]
    result = _format_lrc(segments)
    assert result == "[00:01.00] Hello"


def test_format_lrc_empty_segments():
    assert _format_lrc([]) == ""


def test_transcribe_missing_audio_path():
    client = TestClient(app)
    response = client.post("/v1/transcribe", json={})
    assert response.status_code == 422  # FastAPI validation error for missing required field


def test_transcribe_file_not_found():
    client = TestClient(app)
    response = client.post("/v1/transcribe", json={"audio_path": "/nonexistent/path.mp3"})
    assert response.status_code == 404
    assert "detail" in response.json()
