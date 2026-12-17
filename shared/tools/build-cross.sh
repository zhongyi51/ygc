#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
out=lab/target/bin
mkdir -p "$out"
go build -o "$out/go" ../benchmarks/bench.go
javac -d "$out" ../benchmarks/Bench.java
node --check ../benchmarks/bench.js
