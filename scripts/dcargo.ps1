# Run cargo inside a Linux Rust container (no C++ toolchain needed on Windows).
# Usage:  .\scripts\dcargo.ps1 <cache-name> <cargo args...>
#   .\scripts\dcargo.ps1 data test -p falsify-data
# Each cache name gets its own target volume, so parallel runs do not block each other.
$name = $args[0]
$rest = $args[1..($args.Length - 1)]
docker run --rm `
  -v "${PWD}:/work" `
  -v "falsify-target-${name}:/target" `
  -v falsify-cargo:/usr/local/cargo/registry `
  -e CARGO_TARGET_DIR=/target `
  -w /work rust:latest cargo @rest
