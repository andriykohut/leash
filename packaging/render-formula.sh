#!/bin/sh
# Usage: render-formula.sh VERSION CHECKSUMS_DIR OUTPUT
#
# Renders Formula/leash.rb for VERSION (semver without leading "v") using the
# three release .tar.gz.sha256 files in CHECKSUMS_DIR.
set -eu

if [ "$#" -ne 3 ]; then
	echo "Usage: $0 VERSION CHECKSUMS_DIR OUTPUT" >&2
	exit 2
fi

version=${1#v}
checksums_dir=$2
output=$3

case "$version" in
	""|*[!0-9A-Za-z.+-]*)
		echo "Invalid version: $1" >&2
		exit 1
		;;
esac

read_sha256() {
	target=$1
	file="$checksums_dir/leash-v${version}-${target}.tar.gz.sha256"
	if [ ! -f "$file" ]; then
		echo "Missing checksum file: $file" >&2
		exit 1
	fi
	sha=$(awk 'NR == 1 { print $1 }' "$file")
	if ! printf '%s\n' "$sha" | grep -Eq '^[0-9a-fA-F]{64}$'; then
		echo "Invalid SHA-256 in $file: $sha" >&2
		exit 1
	fi
	printf '%s\n' "$sha" | tr 'A-F' 'a-f'
}

sha_darwin_arm64=$(read_sha256 aarch64-apple-darwin)
sha_linux_x86_64=$(read_sha256 x86_64-unknown-linux-musl)
sha_linux_arm64=$(read_sha256 aarch64-unknown-linux-musl)

mkdir -p "$(dirname "$output")"
cat >"$output" <<EOF
class Leash < Formula
  desc "Run a command and kill every process it started when it ends"
  homepage "https://github.com/andriykohut/leash"
  version "${version}"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/andriykohut/leash/releases/download/v${version}/leash-v${version}-aarch64-apple-darwin.tar.gz"
      sha256 "${sha_darwin_arm64}"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/andriykohut/leash/releases/download/v${version}/leash-v${version}-x86_64-unknown-linux-musl.tar.gz"
      sha256 "${sha_linux_x86_64}"
    end

    on_arm do
      url "https://github.com/andriykohut/leash/releases/download/v${version}/leash-v${version}-aarch64-unknown-linux-musl.tar.gz"
      sha256 "${sha_linux_arm64}"
    end
  end

  def install
    bin.install "leash"
    bash_completion.install "completions/leash.bash" => "leash"
    zsh_completion.install "completions/_leash"
    fish_completion.install "completions/leash.fish"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/leash --version")
  end
end
EOF
