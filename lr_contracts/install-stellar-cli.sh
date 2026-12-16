#!/usr/bin/env bash
# Install the same CLI for local and CI builds without replacing system tools.
set -euo pipefail

version=30.1.0
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)
    target=aarch64-apple-darwin
    digest=e3934674dbc787e9800f1a117b10184624eb54ba8c664407b848f81875d6c2da ;;
  Darwin-x86_64)
    target=x86_64-apple-darwin
    digest=a306b6264c538aa679ca7a4e4fb6b22e4d60ae06859371bfc5b5f96dd6a4f148 ;;
  Linux-x86_64)
    target=x86_64-unknown-linux-gnu
    digest=3b63e324c205273d06bced9a629b8b797b39bd160c75badfc261cebf0fcba67b ;;
  Linux-aarch64)
    target=aarch64-unknown-linux-gnu
    digest=d2cd5fae943762bd0546e76c533e73e6948d1e6bd6f07b64d5dd016cce88eb4f ;;
  *)
    echo "Install Stellar CLI $version for your platform." >&2
    exit 1 ;;
esac

cd "$(dirname "$0")"
mkdir -p target/stellar-cli/bin
cd target/stellar-cli
archive="stellar-cli-$version-$target.tar.gz"
verify() {
    printf '%s  %s\n' "$digest" "$archive" | shasum -a 256 -c -
}
if [[ ! -f "$archive" ]] || ! verify >/dev/null 2>&1; then
    curl --fail --silent --show-error --location --retry 3 --proto '=https' \
        "https://github.com/stellar/stellar-cli/releases/download/v$version/$archive" \
        --output "$archive"
fi
verify
tar -xzf "$archive" -C bin stellar
bin/stellar --version
