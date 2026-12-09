#!/bin/sh
# curl -fsSL https://github.com/plow-pbc/kitchen/releases/latest/download/install.sh | sh
# KITCHEN_UPDATE_URL and KITCHEN_INSTALL_DIR override the release URL and bin directory.
set -eu

releases=${KITCHEN_UPDATE_URL:-https://github.com/plow-pbc/kitchen/releases}
# The minisign public key (id 4A6D013116C5759E) kitchen's releases are signed
# with, RELEASE_KEY in src/update.rs: nothing installs unless the latest.json
# that names the release and the release's SHA256SUMS are signed with it, with
# the trusted comment `kitchen <tag>`.
release_key=RWSedcUWMQFtSqUudjZcwrlSNZhdpiJg41KYmGVXvc9oR1B8+ww7f4eF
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

# minisign checks the signatures if it is installed; otherwise OpenSSL 3 or
# later does, on PATH or where Homebrew keeps it. A minisign signature is an
# Ed25519 signature of the file's BLAKE2b-512 hash, plus one of that signature
# and the trusted comment. The LibreSSL a Mac ships can check neither.
verifier=
if command -v minisign >/dev/null 2>&1; then
	verifier=minisign
else
	for openssl in "$(command -v openssl || true)" /opt/homebrew/opt/openssl/bin/openssl /opt/homebrew/opt/openssl@3/bin/openssl \
		/usr/local/opt/openssl/bin/openssl /usr/local/opt/openssl@3/bin/openssl; do
		if [ -x "$openssl" ] && "$openssl" dgst -blake2b512 /dev/null >/dev/null 2>&1 &&
			"$openssl" pkeyutl -help 2>&1 | grep -q -- -rawin; then
			verifier=openssl
			break
		fi
	done
fi
if [ -z "$verifier" ]; then
	echo "kitchen: checking the release's signatures needs minisign or OpenSSL 3 or later. Install one (for example 'brew install minisign') and run this again." >&2
	exit 1
fi

work=$(mktemp -d)
tmp=
trap 'rm -rf "$work"; [ -z "$tmp" ] || rm -f "$tmp"' EXIT
download() {
	curl -fsSL "$1" -o "$work/$2"
}
# Exits unless $work/$1 is signed with the release key for $tag.
signed() {
	file=$work/$1
	case $verifier in
		minisign)
			minisign -V -P "$release_key" -m "$file" -x "$file.minisig" 2>/dev/null |
				grep -Fqx "Trusted comment: kitchen $tag"
			;;
		openssl)
			# The key and signature bytes follow minisign's 2-byte algorithm
			# and 8-byte key id; the DER header makes the key one openssl reads.
			printf '%s' "$release_key" | "$openssl" base64 -d -A >"$work/key" &&
				{ printf '\060\052\060\005\006\003\053\145\160\003\041\000'; dd if="$work/key" bs=1 skip=10 2>/dev/null; } >"$work/key.der" &&
				sed -n 2p "$file.minisig" | "$openssl" base64 -d -A >"$work/sig" &&
				dd if="$work/sig" of="$work/sig.ed25519" bs=1 skip=10 2>/dev/null &&
				"$openssl" dgst -blake2b512 -binary "$file" >"$work/hash" &&
				"$openssl" pkeyutl -verify -pubin -keyform DER -inkey "$work/key.der" -rawin -in "$work/hash" -sigfile "$work/sig.ed25519" >/dev/null 2>&1 &&
				[ "$(sed -n 3p "$file.minisig")" = "trusted comment: kitchen $tag" ] &&
				{ cat "$work/sig.ed25519"; printf 'kitchen %s' "$tag"; } >"$work/comment" &&
				sed -n 4p "$file.minisig" | "$openssl" base64 -d -A >"$work/comment.sig" &&
				"$openssl" pkeyutl -verify -pubin -keyform DER -inkey "$work/key.der" -rawin -in "$work/comment" -sigfile "$work/comment.sig" >/dev/null 2>&1
			;;
	esac || {
		echo "kitchen: $1 is not signed with kitchen's release key for $tag. Installation stopped." >&2
		exit 1
	}
}

download "$releases/latest/download/latest.json" latest.json
download "$releases/latest/download/latest.json.minisig" latest.json.minisig
tag=$(sed -n 's/.*"tag"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$work/latest.json")
if ! printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+-[1-9][0-9]*$'; then
	echo "kitchen: could not read a release tag from $releases/latest/download/latest.json" >&2
	exit 1
fi
signed latest.json
release=$releases/download/$tag
download "$release/SHA256SUMS" SHA256SUMS
download "$release/SHA256SUMS.minisig" SHA256SUMS.minisig
signed SHA256SUMS
sum=$(awk -v asset="$asset" '$2 == asset { print $1 }' "$work/SHA256SUMS")
if [ -z "$sum" ]; then
	echo "kitchen: $tag's SHA256SUMS lists no $asset" >&2
	exit 1
fi

mkdir -p "$dest"
tmp=$(mktemp "$dest/.kitchen.XXXXXX")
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
tmp=
printf '{"installed":true,"tag":"%s"}\n' "$tag"
case ":$PATH:" in
	*":$dest:"*) ;;
	*) echo "kitchen: add $dest to your PATH" >&2 ;;
esac
