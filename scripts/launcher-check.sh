#!/usr/bin/env bash
# Proof that the plugin's launcher finds or fetches its binary (brief R17a):
# the missing-binary messages, an install from a file:// release, a refused bad checksum, CREWHALL_BIN first,
# and a crewhall on PATH found without the launcher running itself.
# Everything runs under a temp dir with HOME, XDG_DATA_HOME and PATH there; the real home is never touched.
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
launcher_dir="$here/plugin/bin"
cargo build --quiet --manifest-path "$here/Cargo.toml"
real_bin="$here/target/debug/crewhall"
version="$(sed -n 's/^[[:space:]]*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$here/plugin/.claude-plugin/plugin.json" | head -n 1)"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# Only the tools the two scripts need, so no crewhall from the real PATH can be found by accident.
mkdir -p "$tmp/tools"
for t in sh sed dirname uname curl tar gzip mktemp sha256sum awk mv chmod mkdir rm cat ln readlink; do
  ln -s "$(command -v "$t")" "$tmp/tools/$t"
done
export HOME="$tmp/home"
mkdir -p "$HOME"
unset CREWHALL_BIN CREWHALL_RELEASE_BASE XDG_DATA_HOME || true
base_path="$launcher_dir:$tmp/tools"

fail() { echo "FAIL: $*"; exit 1; }
step() { printf '\n== %s\n' "$*"; }
# run <name> <env...> -- <cmd...>: runs with stdout, stderr and the exit code saved under $tmp/<name>.
run() {
  local name="$1"; shift
  local envs=()
  while [ "$1" != "--" ]; do envs+=("$1"); shift; done
  shift
  local code=0
  timeout 20 env "${envs[@]}" "$@" >"$tmp/$name.out" 2>"$tmp/$name.err" </dev/null || code=$?
  echo "$code" >"$tmp/$name.code"
}
expect() {
  local name="$1" code="$2" out="$3" err="$4"
  [ "$(cat "$tmp/$name.code")" = "$code" ] || fail "$name: exit $(cat "$tmp/$name.code"), want $code; stderr: $(cat "$tmp/$name.err")"
  [ "$(cat "$tmp/$name.out")" = "$out" ] || fail "$name: stdout '$(cat "$tmp/$name.out")', want '$out'"
  [ "$(cat "$tmp/$name.err")" = "$err" ] || fail "$name: stderr '$(cat "$tmp/$name.err")', want '$err'"
  echo "ok: $name (exit $code)"
}

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) target=x86_64-unknown-linux-musl ;;
  Linux-aarch64) target=aarch64-unknown-linux-musl ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  Darwin-arm64) target=aarch64-apple-darwin ;;
  *) fail "no release target for $(uname -s) $(uname -m)" ;;
esac

step "a fake release for $target"
rel="$tmp/release/v$version"
mkdir -p "$rel" "$tmp/pack"
cp "$real_bin" "$tmp/pack/crewhall"
tar -czf "$rel/crewhall-$version-$target.tar.gz" -C "$tmp/pack" crewhall
(cd "$rel" && sha256sum "crewhall-$version-$target.tar.gz" >SHA256SUMS)
good_base="file://$tmp/release"
bad="$tmp/bad-release/v$version"
mkdir -p "$bad"
cp "$rel/crewhall-$version-$target.tar.gz" "$bad/"
printf '%s  %s\n' "0000000000000000000000000000000000000000000000000000000000000000" \
  "crewhall-$version-$target.tar.gz" >"$bad/SHA256SUMS"
installed_rel=".local/share/crewhall/bin/crewhall-$version"

step "no binary anywhere (only the launcher on PATH, so it must not run itself)"
missing="crewhall: the binary is not installed; run /crewhall:setup (or cargo install --git https://github.com/dangerdevoloper-cloud/crewhall_ai)"
run start "PATH=$base_path" -- crewhall hook SessionStart
expect start 0 "Crewhall's binary is not installed yet: type /crewhall:setup to fetch it." ""
run pretool "PATH=$base_path" -- crewhall hook PreToolUse
expect pretool 0 "" ""
run other "PATH=$base_path" -- crewhall --version
expect other 127 "" "$missing"
run mcp "PATH=$base_path" -- crewhall mcp
expect mcp 127 "" "$missing"

step "a wrong checksum installs nothing"
run badsum "PATH=$base_path" "CREWHALL_RELEASE_BASE=file://$tmp/bad-release" -- crewhall-install
[ "$(cat "$tmp/badsum.code")" = 1 ] || fail "bad checksum: exit $(cat "$tmp/badsum.code"), want 1"
[ ! -e "$HOME/$installed_rel" ] || fail "bad checksum: a binary was installed"
[ -z "$(ls -A "$HOME/.local/share/crewhall/bin" 2>/dev/null)" ] || fail "bad checksum: the bin dir is not empty"
echo "ok: badsum (exit 1, nothing installed: $(cat "$tmp/badsum.err"))"

step "install from a file:// release, then the launcher runs it"
run install "PATH=$base_path" "CREWHALL_RELEASE_BASE=$good_base" -- crewhall-install
expect install 0 "installed crewhall $version at $HOME/$installed_rel
linked $HOME/.local/bin/crewhall for your terminal
note: $HOME/.local/bin is not on your PATH; add it to use crewhall in your own terminal" ""
[ "$(readlink "$HOME/.local/bin/crewhall")" = "$HOME/$installed_rel" ] || fail "no terminal link to the binary"
[ "$(stat -c %a "$HOME/$installed_rel" 2>/dev/null || stat -f %Lp "$HOME/$installed_rel")" = 755 ] \
  || fail "installed binary is not mode 755"
run after "PATH=$base_path" -- crewhall --version
expect after 0 "crewhall $version" ""

step "XDG_DATA_HOME is honoured"
run xdg_install "PATH=$base_path" "XDG_DATA_HOME=$tmp/xdg" "CREWHALL_RELEASE_BASE=$good_base" -- crewhall-install
expect xdg_install 0 "installed crewhall $version at $tmp/xdg/crewhall/bin/crewhall-$version
linked $HOME/.local/bin/crewhall for your terminal
note: $HOME/.local/bin is not on your PATH; add it to use crewhall in your own terminal" ""

step "a crewhall in ~/.local/bin that is not Crewhall's is left alone"
mv "$HOME/.local/bin/crewhall" "$tmp/link.saved"
printf '#!/bin/sh\necho mine\n' >"$HOME/.local/bin/crewhall"
run foreign "PATH=$base_path" "CREWHALL_RELEASE_BASE=$good_base" -- crewhall-install
expect foreign 0 "installed crewhall $version at $HOME/$installed_rel
left $HOME/.local/bin/crewhall alone: it is not Crewhall's" ""
[ "$(sed -n 2p "$HOME/.local/bin/crewhall")" = "echo mine" ] || fail "a foreign crewhall was replaced"
rm "$HOME/.local/bin/crewhall" && mv "$tmp/link.saved" "$HOME/.local/bin/crewhall"
run xdg_after "PATH=$base_path" "XDG_DATA_HOME=$tmp/xdg" -- crewhall --version
expect xdg_after 0 "crewhall $version" ""

step "CREWHALL_BIN wins over the installed binary"
mkdir -p "$tmp/stub"
printf '#!/bin/sh\necho "stub from CREWHALL_BIN: $*"\n' >"$tmp/stub/override"
chmod 755 "$tmp/stub/override"
run override "PATH=$base_path" "CREWHALL_BIN=$tmp/stub/override" -- crewhall hook Stop
expect override 0 "stub from CREWHALL_BIN: hook Stop" ""

step "a crewhall on PATH is found after the launcher's own directory is skipped"
rm -f "$HOME/$installed_rel"
mkdir -p "$tmp/fakebin"
printf '#!/bin/sh\necho "crewhall from PATH: $*"\n' >"$tmp/fakebin/crewhall"
chmod 755 "$tmp/fakebin/crewhall"
run onpath "PATH=$base_path:$tmp/fakebin" -- crewhall status
expect onpath 0 "crewhall from PATH: status" ""
run onpath_hook "PATH=$base_path:$tmp/fakebin" -- "$launcher_dir/crewhall" hook SessionStart
expect onpath_hook 0 "crewhall from PATH: hook SessionStart" ""

printf '\nLAUNCHER CHECK PASSED\n'
