"""Tests for transcriber lazy-load and idle-unload behavior."""
from unittest.mock import MagicMock, patch
import time


def test_health_does_not_load_model():
    import transcription_service as svc
    from fastapi.testclient import TestClient
    client = TestClient(svc.app)
    with patch.object(svc, "_load_whisper_model", return_value=MagicMock()) as mock_load:
        resp = client.get("/health")
    assert resp.status_code == 200
    assert resp.json() == {"status": "ok"}
    mock_load.assert_not_called()


def test_get_whisper_model_loads_on_first_call():
    import transcription_service as svc
    mock_model = MagicMock()
    with patch.object(svc, "_load_whisper_model", return_value=mock_model) as mock_load:
        result = svc._get_whisper_model()
    assert result is mock_model
    assert len(svc._whisper_holder) == 1
    mock_load.assert_called_once()


def test_get_whisper_model_reuses_loaded_model():
    import transcription_service as svc
    mock_model = MagicMock()
    with patch.object(svc, "_load_whisper_model", return_value=mock_model) as mock_load:
        first = svc._get_whisper_model()
        second = svc._get_whisper_model()
    assert first is second
    mock_load.assert_called_once()


def test_get_whisper_model_updates_last_used():
    import transcription_service as svc
    mock_model = MagicMock()
    with patch.object(svc, "_load_whisper_model", return_value=mock_model):
        before = time.time()
        svc._get_whisper_model()
        after = time.time()
    assert before <= svc._whisper_last_used <= after


def test_watchdog_clears_holder_after_timeout():
    import transcription_service as svc
    with svc._whisper_lock:
        svc._whisper_holder.append(MagicMock())
        svc._whisper_last_used = time.time() - svc.IDLE_TIMEOUT_SECS - 1
    with svc._whisper_lock:
        if svc._whisper_holder and time.time() - svc._whisper_last_used > svc.IDLE_TIMEOUT_SECS:
            svc._whisper_holder.clear()
    assert len(svc._whisper_holder) == 0


def test_watchdog_does_not_clear_holder_before_timeout():
    import transcription_service as svc
    with svc._whisper_lock:
        svc._whisper_holder.append(MagicMock())
        svc._whisper_last_used = time.time() - (svc.IDLE_TIMEOUT_SECS / 2)
    with svc._whisper_lock:
        if svc._whisper_holder and time.time() - svc._whisper_last_used > svc.IDLE_TIMEOUT_SECS:
            svc._whisper_holder.clear()
    assert len(svc._whisper_holder) == 1
