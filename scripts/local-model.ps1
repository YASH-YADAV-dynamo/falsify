# Local OpenAI-compatible LLM via llama.cpp in Docker (no Ollama).
# Usage: .\scripts\local-model.ps1 [stop]
# Override the model with $env:LOCAL_MODEL_REPO (a Hugging Face GGUF repo).
$name = "falsify-local-model"

if ($args[0] -eq "stop") {
  docker rm -f $name
  exit 0
}

$repo = if ($env:LOCAL_MODEL_REPO) { $env:LOCAL_MODEL_REPO } else { "Qwen/Qwen2.5-Coder-7B-Instruct-GGUF" }
New-Item -ItemType Directory -Force models | Out-Null
docker run -d --name $name -p 8080:8080 -v "${PWD}/models:/root/.cache" `
  ghcr.io/ggml-org/llama.cpp:server `
  -hf $repo --host 0.0.0.0 --port 8080

Write-Host "Started (first run downloads the model; watch: docker logs -f $name)."
Write-Host "Add these two lines to .env:"
Write-Host "LOCAL_BASE_URL=http://127.0.0.1:8080/v1"
Write-Host "LOCAL_MODEL=local"
