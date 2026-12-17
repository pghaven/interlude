FROM python:3.11-slim-bookworm
WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends \
    ffmpeg wget && rm -rf /var/lib/apt/lists/*

COPY requirements.txt /app/requirements.txt

RUN pip install --no-cache-dir torch==2.9.0+cpu \
    --extra-index-url https://download.pytorch.org/whl/cpu

RUN pip install --no-cache-dir -r requirements.txt

COPY transcription_service.py /app/transcription_service.py

RUN useradd -m -u 1000 transcriber && \
    mkdir -p /cache && \
    chown transcriber:transcriber /cache

ENV XDG_CACHE_HOME=/cache
USER transcriber
ENV HOME=/home/transcriber

ARG WHISPER_MODEL_BUILD=small
RUN python -c "import whisper; whisper.load_model('${WHISPER_MODEL_BUILD}')"

ENV EMBEDDER_DEVICE=cpu
EXPOSE 8089

CMD ["python", "-m", "uvicorn", "transcription_service:app", "--host", "0.0.0.0", "--port", "8089"]
