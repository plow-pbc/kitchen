#!/bin/sh
# curl -fsSL https://github.com/plow-pbc/kitchen/releases/latest/download/install.sh | sh
# KITCHEN_UPDATE_URL and KITCHEN_INSTALL_DIR override the release URL and bin directory.
set -eu

releases=${KITCHEN_UPDATE_URL:-https://github.com/plow-pbc/kitchen/releases}
dest=${KITCHEN_INSTALL_DIR:-$HOME/.local/bin}
bin=$dest/kitchen

if [ -L "$bin" ]; then
	case $(readlink "$bin") in
		*/claude-kitchen/* | claude-kitchen/*)
			echo "kitchen: $bin points into the Python installation. Run 'uv tool uninstall claude-kitchen' before installing Kitchen." >&2
			exit 1
			;;
	esac
fi
if [ -d "$bin" ]; then
	echo "kitchen: $bin points to a directory. Move it before installing Kitchen." >&2
	exit 1
fi

os=$(uname -s)
arch=$(uname -m)
case "$os-$arch" in
	Darwin-arm64) asset=kitchen-darwin-arm64 ;;
	Darwin-x86_64) asset=kitchen-darwin-x86_64 ;;
	Linux-x86_64) asset=kitchen-linux-x86_64 ;;
	Linux-aarch64 | Linux-arm64) asset=kitchen-linux-aarch64 ;;
	*)
		echo "kitchen: no release binary for $os $arch. Build with 'cargo build --release'." >&2
		exit 1
		;;
esac

manifest=$(curl -fsSL "$releases/latest/download/latest.json")
tag=$(printf '%s\n' "$manifest" | sed -n 's/.*"tag"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')
if ! printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+-[1-9][0-9]*$'; then
	echo "kitchen: could not read a release tag from $releases/latest/download/latest.json" >&2
	exit 1
fi
release=$releases/download/$tag
checksums=$(curl -fsSL "$release/SHA256SUMS")
sum=$(printf '%s\n' "$checksums" | awk -v asset="$asset" '$2 == asset { print $1 }')
if [ -z "$sum" ]; then
	echo "kitchen: $tag's SHA256SUMS lists no $asset" >&2
	exit 1
fi

mkdir -p "$dest"
tmp=$(mktemp "$dest/.kitchen.XXXXXX")
trap 'rm -f "$tmp"' EXIT
curl -fsSL "$release/$asset" -o "$tmp"
case $os in
	Darwin) got=$(shasum -a 256 "$tmp") ;;
	*) got=$(sha256sum "$tmp") ;;
esac
if [ "${got%% *}" != "$sum" ]; then
	echo "kitchen: checksum mismatch for $asset in $tag. Installation stopped." >&2
	exit 1
fi
chmod 755 "$tmp"
mv -f "$tmp" "$bin"
trap - EXIT
printf '{"installed":true,"tag":"%s"}\n' "$tag"
case ":$PATH:" in
	*":$dest:"*) ;;
	*) echo "kitchen: add $dest to your PATH" >&2 ;;
esac
