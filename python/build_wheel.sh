#!/bin/sh
# Build the rustyms wheel: the Python module, plus the rustyms program that
# plot(..., gui=True) runs to open the interactive window. Extra arguments
# go to `maturin build`. The wheel ends up in ../target/wheels/.
set -e
cd "$(dirname "$0")"
cargo build --release --bin rustyms --manifest-path ../Cargo.toml
mkdir -p rustyms.data/scripts
cp ../target/release/rustyms rustyms.data/scripts/rustyms
maturin build --release "$@"
