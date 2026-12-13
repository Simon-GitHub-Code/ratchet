#!/bin/sh
set -eu

event="${1:-}"
script_dir="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
plugin_root="${CLAUDE_PLUGIN_ROOT:-$(dirname -- "$script_dir")}"
export RATCHET_PLUGIN_ROOT="$plugin_root"

ver="$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$plugin_root/.claude-plugin/plugin.json" 2>/dev/null | head -n 1)"

os_name="$(uname -s 2>/dev/null || printf unknown)"
arch_name="$(uname -m 2>/dev/null || printf unknown)"
target=""
case "$os_name:$arch_name" in
  Linux:x86_64|Linux:amd64) target="linux-x86_64" ;;
  Linux:aarch64|Linux:arm64) target="linux-aarch64" ;;
  Darwin:arm64|Darwin:aarch64) target="macos-aarch64" ;;
  Darwin:x86_64|Darwin:amd64) target="macos-x86_64" ;;
esac

cache_root="${RATCHET_BIN_CACHE_DIR:-${HOME:+${HOME}/.ratchet/bin}}"
cache_bin=""
if [ -n "$cache_root" ] && [ -n "$ver" ] && [ -n "$target" ]; then
  cache_bin="${cache_root}/${ver}/${target}/ratchet"
fi

bin=""
fallback_bin=""
if [ -n "${RATCHET_BIN:-}" ] && [ -f "$RATCHET_BIN" ] && [ -x "$RATCHET_BIN" ]; then
  bin="$RATCHET_BIN"
elif [ -n "$cache_bin" ] && [ -f "$cache_bin" ] && [ -x "$cache_bin" ]; then
  bin="$cache_bin"
else
  found="$(command -v ratchet 2>/dev/null || true)"
  if [ -n "$found" ] && [ -f "$found" ] && [ -x "$found" ]; then
    found_ver="$("$found" --version 2>/dev/null | awk '{print $2}' 2>/dev/null || true)"
    if [ -z "$ver" ] || [ "$found_ver" = "$ver" ]; then
      bin="$found"
    else
      fallback_bin="$found"
    fi
  fi
fi

if [ -z "$bin" ] && [ "${RATCHET_OFFLINE:-0}" != "1" ] && [ "${RATCHET_NO_DOWNLOAD:-0}" != "1" ] && [ -n "$cache_bin" ] && [ -n "$ver" ] && [ -n "$target" ] && command -v curl >/dev/null 2>&1; then
  base_url="${RATCHET_RELEASE_BASE_URL:-https://github.com/Simon-GitHub-Code/ratchet/releases/download}"
  base_url="${base_url%/}"
  tmp_dir="$(mktemp -d 2>/dev/null || true)"
  if [ -n "$tmp_dir" ]; then
    trap 'rm -rf "$tmp_dir"' EXIT INT TERM
    sums_file="${tmp_dir}/SHA256SUMS"
    if curl -fsSL --connect-timeout 5 --max-time 25 "${base_url}/v${ver}/SHA256SUMS" -o "$sums_file" 2>/dev/null; then
      tar_asset="ratchet-${ver}-${target}.tar.gz"
      raw_asset="ratchet-${target}"
      asset=""
      expected="$(awk -v a="$tar_asset" 'NF>=2 { f=$2; sub(/^\*/, "", f); if (f == a) { print tolower($1); exit } }' "$sums_file" 2>/dev/null || true)"
      if [ -n "$expected" ]; then
        asset="$tar_asset"
      else
        expected="$(awk -v a="$raw_asset" 'NF>=2 { f=$2; sub(/^\*/, "", f); if (f == a) { print tolower($1); exit } }' "$sums_file" 2>/dev/null || true)"
        if [ -n "$expected" ]; then
          asset="$raw_asset"
        fi
      fi
      if [ -n "$asset" ] && curl -fsSL --connect-timeout 5 --max-time 25 "${base_url}/v${ver}/${asset}" -o "${tmp_dir}/${asset}" 2>/dev/null; then
        actual=""
        if command -v sha256sum >/dev/null 2>&1; then
          actual="$(sha256sum "${tmp_dir}/${asset}" | awk '{print tolower($1)}')"
        elif command -v shasum >/dev/null 2>&1; then
          actual="$(shasum -a 256 "${tmp_dir}/${asset}" | awk '{print tolower($1)}')"
        fi
        if [ -n "$actual" ] && [ "$actual" = "$expected" ]; then
          staged=""
          if [ "$asset" = "$tar_asset" ]; then
            if tar -xzf "${tmp_dir}/${asset}" -C "$tmp_dir" ratchet 2>/dev/null && [ -f "${tmp_dir}/ratchet" ]; then
              staged="${tmp_dir}/ratchet"
            fi
          else
            staged="${tmp_dir}/${asset}"
          fi
          if [ -n "$staged" ] && [ -f "$staged" ]; then
            mkdir -p "$(dirname -- "$cache_bin")"
            tmp_install="${cache_bin}.tmp.$$"
            if cp "$staged" "$tmp_install" && chmod 0755 "$tmp_install" && mv -f "$tmp_install" "$cache_bin"; then
              bin="$cache_bin"
            else
              rm -f "$tmp_install"
            fi
          fi
        fi
      fi
    fi
    rm -rf "$tmp_dir"
    trap - EXIT INT TERM
  fi
fi

if [ -z "$bin" ] && [ -n "$fallback_bin" ]; then
  bin="$fallback_bin"
fi

if [ "$event" = "--resolve" ]; then
  if [ -n "$bin" ] && [ -f "$bin" ] && [ -x "$bin" ]; then
    printf '%s\n' "$bin"
    exit 0
  fi
  printf 'ratchet-hook: compiled ratchet binary not found (set RATCHET_BIN or install ratchet v%s for %s)\n' "${ver:-unknown}" "${target:-unknown}" >&2
  exit 2
fi

if [ -n "$bin" ] && [ -f "$bin" ] && [ -x "$bin" ]; then
  exec "$bin" hook "$@"
fi

case "$event" in
  pre-tool|PreToolUse)
    printf 'ratchet-hook: compiled ratchet binary not found (set RATCHET_BIN or install ratchet v%s for %s)\n' "${ver:-unknown}" "${target:-unknown}" >&2
    exit 2
    ;;
  *)
    exit 0
    ;;
esac
