#!/usr/bin/env bash
# Build a plugin and lay it out the way RSPlayer loads it:
#
#   dist/<id>/plugin.toml
#   dist/<id>/<executable>
#   dist/<id>-<version>-<target>.tar.gz   (unpacks to <id>/)
#
# With --packages (Linux targets), also the plugin's deb and rpm from its
# [package.metadata.deb] / [package.metadata.generate-rpm]:
#
#   dist/rsplayer-plugin-<id>_<version>_<arch>.deb
#   dist/rsplayer-plugin-<id>-<version>-1.<arch>.rpm
#
# Usage: scripts/package.sh <plugin-dir-name> [--target <triple>] [--cross]
#                           [--packages] [--install <rsplayer-data-dir>]
#
# --cross builds with `cross` (Docker) instead of cargo, for other targets.
# --packages needs cargo-deb and cargo-generate-rpm.
# --install copies dist/<id>/ into <rsplayer-data-dir>/plugins/, e.g.
# ../rsplayer/.run for a local `cargo make run_local`.
set -euo pipefail

cd "$(dirname "$0")/.."
plugin="${1:?usage: scripts/package.sh <plugin-dir-name> [--target <triple>] [--cross] [--packages] [--install <dir>]}"
shift
target=""
install_dir=""
builder="cargo"
packages=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --target) target="$2"; shift 2 ;;
        --cross) builder="cross"; shift ;;
        --packages) packages=1; shift ;;
        --install) install_dir="$2"; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

dir="plugins/$plugin"
manifest="$dir/plugin.toml"
[[ -f "$manifest" ]] || { echo "no $manifest" >&2; exit 1; }

# Top-level `key = "value"` from plugin.toml (enough for id and version).
field() { sed -n "s/^$1 *= *\"\(.*\)\"/\1/p" "$manifest" | head -1; }
# A key from the [executable] table.
exe_field() { sed -n '/^\[executable\]/,/^\[/p' "$manifest" | sed -n "s/^$1 *= *\"\(.*\)\"/\1/p" | head -1; }

id="$(field id)"
version="$(field version)"
host_target="$(rustc -vV | sed -n 's/^host: //p')"
triple="${target:-$host_target}"

exe="$(exe_field default)"
if [[ "$triple" == *windows* ]]; then
    exe="$(exe_field windows)"; exe="${exe:-$(exe_field default).exe}"
elif [[ "$triple" == *apple* ]]; then
    exe="$(exe_field macos)"; exe="${exe:-$(exe_field default)}"
elif [[ "$triple" == *linux* ]]; then
    exe="$(exe_field linux)"; exe="${exe:-$(exe_field default)}"
fi

cargo_args=(build --release -p "$plugin")
out="target/release"
if [[ -n "$target" ]]; then
    cargo_args+=(--target "$target")
    out="target/$target/release"
fi
"$builder" "${cargo_args[@]}"

rm -rf "dist/$id"
mkdir -p "dist/$id"
cp "$manifest" "dist/$id/plugin.toml"
cp "$out/$exe" "dist/$id/$exe"
tar -C dist -czf "dist/$id-$version-$triple.tar.gz" "$id"
echo "packaged dist/$id-$version-$triple.tar.gz"

if [[ -n "$packages" ]]; then
    [[ "$triple" == *linux* ]] || { echo "--packages is for Linux targets" >&2; exit 2; }
    case "$triple" in
        x86_64-*) deb_arch=amd64; rpm_arch=x86_64 ;;
        aarch64-*) deb_arch=arm64; rpm_arch=aarch64 ;;
        armv7-*) deb_arch=armhf; rpm_arch=armv7hl ;;
        arm-*) deb_arch=armhf; rpm_arch=armv6hl ;;
        riscv64*) deb_arch=riscv64; rpm_arch=riscv64 ;;
        *) echo "no package architecture for $triple" >&2; exit 2 ;;
    esac
    name="rsplayer-plugin-$id"
    # Both tools read the binary from target/release, or from
    # target/<triple>/release with --target.
    target_args=()
    [[ -n "$target" ]] && target_args=(--target "$target")
    deb="dist/${name}_${version}_${deb_arch}.deb"
    cargo deb --no-build --no-strip -p "$plugin" "${target_args[@]}" -o "$deb"
    rpm="dist/${name}-${version}-1.${rpm_arch}.rpm"
    cargo generate-rpm -p "$dir" "${target_args[@]}" --arch "$rpm_arch" --payload-compress gzip -o "$rpm"
    echo "packaged $deb"
    echo "packaged $rpm"
fi

if [[ -n "$install_dir" ]]; then
    mkdir -p "$install_dir/plugins"
    rm -rf "${install_dir:?}/plugins/$id"
    cp -r "dist/$id" "$install_dir/plugins/$id"
    echo "installed into $install_dir/plugins/$id (restart RSPlayer to load it)"
fi
