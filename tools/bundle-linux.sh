#!/usr/bin/env bash
# Packages Open Explorer on Linux into:
#   - OpenExplorer-<label>-linux-<arch>.tar.gz
#   - OpenExplorer-<label>-linux-<arch>.deb
#   - OpenExplorer-<label>-linux-<arch>.AppImage
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo_root"

version=""
label=""
bin_path="target/release/openexplorer"
out_dir="dist"
arch=""
rune_bin="${RUNE_BIN:-rune}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      version=$2
      shift 2
      ;;
    --label)
      label=$2
      shift 2
      ;;
    --bin-path)
      bin_path=$2
      shift 2
      ;;
    --out-dir)
      out_dir=$2
      shift 2
      ;;
    --arch)
      arch=$2
      shift 2
      ;;
    --rune)
      rune_bin=$2
      shift 2
      ;;
    -h|--help)
      echo "Usage: $0 [--version VER] [--label LABEL] [--bin-path PATH] [--out-dir DIR] [--arch x64|arm64] [--rune BIN]"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

if [[ -z "$version" ]]; then
  version=$(grep -m1 '^version = ' Cargo.toml | cut -d '"' -f2)
fi
if [[ -z "$label" ]]; then
  label="$version"
fi
if [[ -z "$arch" ]]; then
  case "$(uname -m)" in
    x86_64|amd64) arch="x64" ;;
    aarch64|arm64) arch="arm64" ;;
    *)
      echo "Unsupported Linux architecture: $(uname -m)" >&2
      exit 1
      ;;
  esac
fi

if [[ ! -f "$bin_path" ]]; then
  echo "Binary not found: $bin_path" >&2
  exit 1
fi
chmod +x "$bin_path"

mkdir -p "$out_dir"
stage_dir=$(mktemp -d "${TMPDIR:-/tmp}/openexplorer-linux-bundle.XXXXXX")
trap 'rm -rf "$stage_dir"' EXIT

pkg="OpenExplorer-${label}-linux-${arch}"
tar czf "$out_dir/${pkg}.tar.gz" -C "$(dirname "$bin_path")" "$(basename "$bin_path")"

bundle_args=(
  bundle
  --manifest-path crates/app/Cargo.toml
  --format deb,appimage
  --bin-path "$bin_path"
  --out-dir "$stage_dir"
  --version "$version"
)

cli_bin="$(dirname "$bin_path")/openexplorer-cli"
if [[ -f "$cli_bin" ]]; then
  chmod +x "$cli_bin"
  bundle_args+=(--resource "${cli_bin}:openexplorer-cli")
fi

# Run appimagetool without requiring libfuse2 / FUSE in containers and CI runners.
export APPIMAGE_EXTRACT_AND_RUN=1
"$rune_bin" "${bundle_args[@]}"

deb_src=$(find "$stage_dir" -maxdepth 1 -type f -name '*.deb' | head -n1)
appimage_src=$(find "$stage_dir" -maxdepth 1 -type f -name '*.AppImage' | head -n1)

if [[ -z "$deb_src" || ! -s "$deb_src" ]]; then
  echo "rune bundle did not produce a .deb package in $stage_dir" >&2
  exit 1
fi
if [[ -z "$appimage_src" || ! -s "$appimage_src" ]]; then
  echo "rune bundle did not produce an .AppImage package in $stage_dir" >&2
  exit 1
fi

mv -f "$deb_src" "$out_dir/${pkg}.deb"
mv -f "$appimage_src" "$out_dir/${pkg}.AppImage"
chmod +x "$out_dir/${pkg}.AppImage"

ls -lh "$out_dir/${pkg}.tar.gz" "$out_dir/${pkg}.deb" "$out_dir/${pkg}.AppImage"
