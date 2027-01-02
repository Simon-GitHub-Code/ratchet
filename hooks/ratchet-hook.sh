#!/bin/sh
set -eu

event="${1:-}"
if [ -n "${CLAUDE_PLUGIN_ROOT:-}" ]; then
  plugin_root="$CLAUDE_PLUGIN_ROOT"
else
  case "$0" in
    /*)
      script_dir="${0%/*}"
      plugin_root="${script_dir%/*}"
      ;;
    *)
      script_dir="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
      plugin_root="$(dirname -- "$script_dir")"
      ;;
  esac
fi
export RATCHET_PLUGIN_ROOT="$plugin_root"

if [ -n "${RATCHET_BIN:-}" ] && [ -f "$RATCHET_BIN" ] && [ -x "$RATCHET_BIN" ]; then
  if [ "$event" = "--resolve" ]; then
    printf '%s\n' "$RATCHET_BIN"
    exit 0
  fi
  exec "$RATCHET_BIN" hook "$@"
fi

ver=""
if [ -f "$plugin_root/.claude-plugin/plugin.json" ]; then
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
      *'"version"'*)
        rest="${line#*\"version\"}"
        rest="${rest#*\"}"
        ver="${rest%%\"*}"
        break
        ;;
    esac
  done < "$plugin_root/.claude-plugin/plugin.json"
fi

cache_root="${RATCHET_BIN_CACHE_DIR:-${HOME:+${HOME}/.ratchet/bin}}"
if [ "$event" != "--resolve" ] && [ -n "$cache_root" ] && [ -n "$ver" ] && [ -x "${cache_root}/${ver}/current" ]; then
  exec "${cache_root}/${ver}/current" hook "$@"
fi

os_arch="$(uname -sm 2>/dev/null || printf unknown)"
target=""
case "$os_arch" in
  "Linux x86_64"|"Linux amd64") target="linux-x86_64" ;;
  "Linux aarch64"|"Linux arm64") target="linux-aarch64" ;;
  "Darwin arm64"|"Darwin aarch64") target="macos-aarch64" ;;
  "Darwin x86_64"|"Darwin amd64") target="macos-x86_64" ;;
esac

cache_bin=""
if [ -n "$cache_root" ] && [ -n "$ver" ] && [ -n "$target" ]; then
  cache_bin="${cache_root}/${ver}/${target}/ratchet"
fi

bin=""
fallback_bin=""
if [ -n "$cache_bin" ] && [ -f "$cache_bin" ] && [ -x "$cache_bin" ]; then
  bin="$cache_bin"
  if [ -n "$ver" ] && [ -n "$target" ] && [ ! -e "${cache_root}/${ver}/current" ]; then
    ln -sf "${target}/ratchet" "${cache_root}/${ver}/current" 2>/dev/null || true
  fi
else
  found="$(command -v ratchet 2>/dev/null || true)"
  if [ -n "$found" ] && [ -f "$found" ] && [ -x "$found" ]; then
    found_out="$("$found" --version 2>/dev/null || true)"
    found_ver="${found_out#* }"
    found_ver="${found_ver%% *}"
    found_ver="${found_ver%%
*}"
    if [ -z "$ver" ] || [ "$found_ver" = "$ver" ]; then
      bin="$found"
    else
      fallback_bin="$found"
    fi
  fi
fi

lock_dir=""
held_lock=0
tmp_dir=""

cleanup_stage() {
  if [ -n "$tmp_dir" ]; then
    rm -rf "$tmp_dir"
    tmp_dir=""
  fi
  if [ "$held_lock" = "1" ] && [ -n "$lock_dir" ]; then
    rm -rf "$lock_dir"
    held_lock=0
  fi
}

acquire_cache_lock() {
  if [ -z "$cache_bin" ]; then
    return 0
  fi
  mkdir -p "$(dirname -- "$cache_bin")"
  lock_dir="${cache_bin}.lock"
  if mkdir "$lock_dir" 2>/dev/null; then
    held_lock=1
    printf '%s\n' "$$" > "${lock_dir}/pid" 2>/dev/null || true
    return 0
  fi
  if [ -f "${lock_dir}/pid" ]; then
    lock_pid=""
    IFS= read -r lock_pid < "${lock_dir}/pid" 2>/dev/null || true
    if [ -n "$lock_pid" ] && ! kill -0 "$lock_pid" 2>/dev/null; then
      rm -rf "$lock_dir"
      if mkdir "$lock_dir" 2>/dev/null; then
        held_lock=1
        printf '%s\n' "$$" > "${lock_dir}/pid" 2>/dev/null || true
        return 0
      fi
    fi
  fi
  waited=0
  while [ "$waited" -lt 80 ]; do
    if [ -f "$cache_bin" ] && [ -x "$cache_bin" ]; then
      bin="$cache_bin"
      return 1
    fi
    if [ ! -d "$lock_dir" ]; then
      if mkdir "$lock_dir" 2>/dev/null; then
        held_lock=1
        printf '%s\n' "$$" > "${lock_dir}/pid" 2>/dev/null || true
        return 0
      fi
    fi
    if command -v sleep >/dev/null 2>&1; then
      sleep 0.1 2>/dev/null || sleep 1
    fi
    waited=$((waited + 1))
  done
  return 1
}

stage_into_cache() {
  src_file="$1"
  if [ -z "$cache_bin" ]; then
    bin="$src_file"
    return 0
  fi
  mkdir -p "$(dirname -- "$cache_bin")"
  tmp_install="${cache_bin}.tmp.$$"
  if cp "$src_file" "$tmp_install" && chmod 0755 "$tmp_install" && mv -f "$tmp_install" "$cache_bin"; then
    if [ -n "$ver" ] && [ -n "$target" ]; then
      ln -sf "${target}/ratchet" "${cache_root}/${ver}/current" 2>/dev/null || true
    fi
    bin="$cache_bin"
    return 0
  fi
  rm -f "$tmp_install"
  return 1
}

if [ -z "$bin" ] && [ "${RATCHET_OFFLINE:-0}" != "1" ] && [ "${RATCHET_NO_DOWNLOAD:-0}" != "1" ] && [ -n "$cache_bin" ] && [ -n "$ver" ] && [ -n "$target" ] && command -v curl >/dev/null 2>&1; then
  trap 'cleanup_stage' EXIT INT TERM
  if acquire_cache_lock; then
    if [ -f "$cache_bin" ] && [ -x "$cache_bin" ]; then
      bin="$cache_bin"
    else
      base_url="${RATCHET_RELEASE_BASE_URL:-https://github.com/Simon-GitHub-Code/ratchet/releases/download}"
      base_url="${base_url%/}"
      tmp_dir="$(mktemp -d 2>/dev/null || true)"
      if [ -n "$tmp_dir" ]; then
        sums_file="${tmp_dir}/SHA256SUMS"
        if curl -fsSL --connect-timeout 3 --max-time 3 "${base_url}/v${ver}/SHA256SUMS" -o "$sums_file" 2>/dev/null; then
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
          if [ -n "$asset" ] && curl -fsSL --connect-timeout 3 --max-time 4 "${base_url}/v${ver}/${asset}" -o "${tmp_dir}/${asset}" 2>/dev/null; then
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
                stage_into_cache "$staged" || true
              fi
            fi
          fi
        fi
      fi
    fi
  fi
  cleanup_stage
  trap - EXIT INT TERM
fi

if [ -z "$bin" ] && [ -z "$fallback_bin" ] && [ -f "$plugin_root/Cargo.toml" ] && command -v cargo >/dev/null 2>&1; then
  trap 'cleanup_stage' EXIT INT TERM
  if acquire_cache_lock; then
    if [ -n "$cache_bin" ] && [ -f "$cache_bin" ] && [ -x "$cache_bin" ]; then
      bin="$cache_bin"
    elif cargo build --release --locked --manifest-path "$plugin_root/Cargo.toml" --bin ratchet >/dev/null 2>&1; then
      built_bin="${CARGO_TARGET_DIR:-$plugin_root/target}/release/ratchet"
      if [ -f "$built_bin" ] && [ -x "$built_bin" ]; then
        stage_into_cache "$built_bin" || bin="$built_bin"
      fi
    fi
  fi
  cleanup_stage
  trap - EXIT INT TERM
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
