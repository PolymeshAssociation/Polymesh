#!/bin/bash
# Point every polkadot-sdk git dependency at a local SDK clone, or restore the git sources.
#
# Usage: scripts/sdk-local-patch.sh [--enable|--disable] [SDK_DIR]
# SDK_DIR defaults to ../polkadot-sdk relative to the repository root.
set -euo pipefail

mode="--enable"
sdk_dir="../polkadot-sdk"
for arg in "$@"; do
	case "$arg" in
		--enable|--disable) mode="$arg" ;;
		-*) echo "unknown option: $arg" >&2; exit 2 ;;
		*) sdk_dir="$arg" ;;
	esac
done

root="$(cd "$(dirname "$0")/.." && pwd)"
metadata="$(mktemp)"
trap 'rm -f "$metadata"' EXIT

if [ "$mode" = "--enable" ]; then
	case "$sdk_dir" in
		/*) sdk_abs="$sdk_dir" ;;
		*) sdk_abs="$root/$sdk_dir" ;;
	esac
	cargo metadata --no-deps --format-version 1 --manifest-path "$sdk_abs/Cargo.toml" > "$metadata"
fi

python3 - "$mode" "$root" "$metadata" <<'PY'
import json
import os
import re
import pathlib
import sys

try:
    import tomllib
except ModuleNotFoundError:  # python < 3.11
    tomllib = None

mode, root, metadata_path = sys.argv[1], sys.argv[2], sys.argv[3]
cargo_toml = pathlib.Path(root) / "Cargo.toml"
lock_path = pathlib.Path(root) / "Cargo.lock"
git_url = "https://github.com/PolymeshAssociation/polkadot-sdk"
text = cargo_toml.read_text()
branch_match = re.search(r'sp-core = \{ git = "' + re.escape(git_url) + r'", branch = "([^"]+)"', text)
if not branch_match:
    sys.exit(f"no branch for {git_url} in Cargo.toml")
branch = branch_match.group(1)
git_source = f"git+{git_url}?branch={branch}"
git_line = '{{ git = "{url}", branch = "' + branch + '" }}' 
begin = "# BEGIN sdk-local-patch"
end = "# END sdk-local-patch"
crates_io_redirects = ["sp-core", "sp-io", "sp-runtime", "sp-crypto-hashing"]

lines = text.splitlines(keepends=True)


def strip_block(lines):
    out, skipping = [], False
    for line in lines:
        if line.strip() == begin:
            skipping = True
            continue
        if line.strip() == end:
            skipping = False
            continue
        if not skipping:
            out.append(line)
    return out


lines = strip_block(lines)

if mode == "--enable":
    metadata = json.loads(pathlib.Path(metadata_path).read_text())
    by_name_version = {}
    for pkg in metadata["packages"]:
        by_name_version[(pkg["name"], pkg["version"])] = str(
            pathlib.Path(pkg["manifest_path"]).parent
        )

    if tomllib is None:
        sys.exit("python3 with tomllib (>= 3.11) is required")
    lock = tomllib.loads(lock_path.read_text())
    selected = {}
    warned = set()
    for pkg in lock["package"]:
        key = (pkg["name"], pkg["version"])
        source = pkg.get("source", "")
        if not source.startswith(git_source):
            continue
        if key in by_name_version:
            rel = os.path.relpath(by_name_version[key], root)
            selected[pkg["name"]] = rel
        elif pkg["name"] not in warned:
            local_versions = sorted(v for n, v in by_name_version if n == pkg["name"])
            print(
                f"warning: {pkg['name']} {pkg['version']} is in the lock but the local SDK has "
                f"{', '.join(local_versions) or 'no such crate'}; not patched",
                file=sys.stderr,
            )
            warned.add(pkg["name"])
    missing = [n for n in crates_io_redirects if n not in selected]
    if missing:
        sys.exit(f"no local path for: {', '.join(missing)}")

    in_pinned = False
    for i, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("[") and not stripped.startswith("[["):
            in_pinned = stripped == "[patch.crates-io]"
            continue
        if in_pinned:
            for name in crates_io_redirects:
                if stripped.startswith(f"{name} ="):
                    lines[i] = f'{name} = {{ path = "{selected[name]}" }}\n'
                    break

    block = [f"{begin}\n", f'[patch."{git_url}"]\n']
    block += [f'{name} = {{ path = "{selected[name]}" }}\n' for name in sorted(selected)]
    block.append(f"{end}\n")
    if lines and not lines[-1].endswith("\n"):
        lines[-1] += "\n"
    lines += ["\n"] + block
else:
    in_pinned = False
    for i, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("[") and not stripped.startswith("[["):
            in_pinned = stripped == "[patch.crates-io]"
            continue
        if in_pinned:
            for name in crates_io_redirects:
                if stripped.startswith(f"{name} ="):
                    lines[i] = f'{name} = {git_line.format(url=git_url)}\n'
                    break

cargo_toml.write_text("".join(lines))
PY
