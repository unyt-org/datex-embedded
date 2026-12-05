#!/usr/bin/env bash
set -euo pipefail

if [ -f "$HOME/export-esp.sh" ]; then
  source "$HOME/export-esp.sh"
fi

cargo clippy \
  -p datex-embedded \
  --target riscv32imc-unknown-none-elf \
  --features target_esp32s3 \
  --fix \
  --allow-dirty

cargo fmt --all
git commit -a -m "fmt"