#!/bin/sh
# Builds dist/twin-linux-x64.tar.gz in a container. It runs on any x86-64 Linux with glibc 2.34 or newer.
set -eu
cd "$(dirname "$0")"
mkdir -p dist
docker run --rm --platform linux/amd64 -v "$PWD":/src:ro -v "$PWD/dist":/dist quay.io/pypa/manylinux_2_34_x86_64 sh -euc '
  yum install -y -q openssl-devel perl-core >/dev/null
  curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal >/dev/null 2>&1
  . ~/.cargo/env
  cd /src
  CARGO_TARGET_DIR=/tmp/target cargo build --release --locked --bin twin
  tar czf /dist/twin-linux-x64.tar.gz -C /tmp/target/release twin'
(cd dist && shasum -a 256 twin-linux-x64.tar.gz)
