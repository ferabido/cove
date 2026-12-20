#!/usr/bin/env bash
# Fails when server code can start a child process (CLAUDE.md, "No child processes").
#
# Scanned:     crates/*/src/**/*.rs and crates/*/build.rs of every crate except crates/cove-test.
# Not scanned: crates/cove-test (the harness may start git/ferabido clients for tests) and crates/*/tests/.
# Policy:      unit tests inside src/ must not start programs either. Tests that need clients live
#              in tests/ directories or in cove-test.
# Exceptions:  ci/process-allowlist.txt, lines `path:fixed-string  # reason` (see docs/dev/ci.md).
set -u

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root" || exit 2
allowlist=ci/process-allowlist.txt

ident='[^A-Za-z0-9_]'
pattern="process::Command|process::\{[^}]*Command|Command::new|tokio::process|std::os::unix::process"
pattern="$pattern|(^|$ident)(fork|vfork|execv|execve|execvp|execvpe|execl|execle|execlp|fexecve|posix_spawn|posix_spawnp)[[:space:]]*\("
pattern="$pattern|(^|$ident)(duct|subprocess|xshell)($ident|\$)"

files=()
for dir in crates/*; do
  name=$(basename "$dir")
  [ "$name" = cove-test ] && continue
  [ -f "$dir/build.rs" ] && files+=("$dir/build.rs")
  if [ -d "$dir/src" ]; then
    while IFS= read -r f; do files+=("$f"); done < <(find "$dir/src" -type f -name '*.rs' | sort)
  fi
done

# Allow-list entries: path<TAB>fixed string. A reason after '#' is mandatory.
allow_paths=()
allow_pats=()
if [ -f "$allowlist" ]; then
  n=0
  while IFS= read -r line || [ -n "$line" ]; do
    n=$((n + 1))
    case "$line" in ''|'#'*) continue ;; esac
    case "$line" in
      *'#'*) ;;
      *) echo "$allowlist:$n: entry without a reason comment ('# reason')" >&2; exit 2 ;;
    esac
    entry=${line%%#*}
    entry=$(printf '%s' "$entry" | sed 's/[[:space:]]*$//')
    reason=$(printf '%s' "${line#*#}" | tr -d '[:space:]')
    if [ -z "$reason" ]; then echo "$allowlist:$n: empty reason" >&2; exit 2; fi
    allow_paths+=("${entry%%:*}")
    allow_pats+=("${entry#*:}")
  done < "$allowlist"
fi

status=0
if [ "${#files[@]}" -gt 0 ]; then
  while IFS= read -r hit; do
    [ -z "$hit" ] && continue
    file=${hit%%:*}; rest=${hit#*:}; text=${rest#*:}
    # Skip comment-only lines.
    trimmed=${text#"${text%%[![:space:]]*}"}
    case "$trimmed" in //*) continue ;; esac
    allowed=0
    for i in "${!allow_paths[@]}"; do
      if [ "${allow_paths[$i]}" = "$file" ] && [[ "$text" == *"${allow_pats[$i]}"* ]]; then allowed=1; break; fi
    done
    [ "$allowed" -eq 1 ] && continue
    echo "$file:$rest" >&2
    status=1
  done < <(grep -nE "$pattern" "${files[@]}" | sed -E 's/^([^:]+):([0-9]+):/\1:\2:/')
fi

if [ "$status" -ne 0 ]; then
  echo "error: server code must not start programs (see docs/dev/ci.md, ci/process-allowlist.txt)" >&2
fi
exit "$status"
