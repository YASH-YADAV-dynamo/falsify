#!/usr/bin/env sh
# Local OpenAI-compatible LLM via llama.cpp in Docker (no Ollama).
# Usage: scripts/local-model.sh [stop]
# Override the model with LOCAL_MODEL_REPO (a Hugging Face GGUF repo).
set -eu
NAME=falsify-local-model

if [ "${1:-}" = "stop" ]; then
  docker rm -f "$NAME"
  exit 0
fi

mkdir -p models
docker run -d --name "$NAME" -p 8080:8080 -v "$(pwd)/models:/root/.cache" \
  ghcr.io/ggml-org/llama.cpp:server \
  -hf "${LOCAL_MODEL_REPO:-Qwen/Qwen2.5-Coder-7B-Instruct-GGUF}" --host 0.0.0.0 --port 8080

echo "Started (first run downloads the model; watch: docker logs -f $NAME)."
echo "Add these two lines to .env:"
echo "LOCAL_BASE_URL=http://127.0.0.1:8080/v1"
echo "LOCAL_MODEL=local"
