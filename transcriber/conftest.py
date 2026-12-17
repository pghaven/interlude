import pytest


@pytest.fixture(autouse=True)
def reset_whisper_state():
    """Reset transcriber module state before each test to prevent state leakage."""
    import transcription_service as svc
    with svc._whisper_lock:
        svc._whisper_holder.clear()
        svc._whisper_last_used = 0.0
    yield
    with svc._whisper_lock:
        svc._whisper_holder.clear()
        svc._whisper_last_used = 0.0
