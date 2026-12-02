#!/usr/bin/env bash
set -euo pipefail
umask 077
python3 -c 'import sys; raise SystemExit(sys.version_info < (3, 11))' || {
    printf '%s\n' 'MuxDock Host installation requires Python 3.11 or newer.' >&2
    exit 1
}
task_script_dir="$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$task_script_dir/installer.py" "$@"
