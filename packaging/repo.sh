#!/bin/sh
# Usage: repo.sh PACKAGES SITE
#
# Builds signed apt and dnf repositories from the .deb and .rpm files in the
# directory PACKAGES into the directory SITE. Signs the indexes with the secret
# key in the gpg keyring. Fails if an RPM is unsigned, or if any signature does
# not match PUBLIC_KEY (default: packaging/leash.asc).
set -eu

if [ "$#" -ne 2 ]; then
	echo "Usage: $0 PACKAGES SITE" >&2
	exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
packages=$1
site=$2
public_key=${PUBLIC_KEY:-$here/leash.asc}

if [ ! -f "$public_key" ]; then
	echo "Public key not found: $public_key" >&2
	exit 1
fi

set -- "$packages"/*.deb
if [ ! -f "$1" ]; then
	echo "No .deb packages found in $packages" >&2
	exit 1
fi

set -- "$packages"/*.rpm
if [ ! -f "$1" ]; then
	echo "No .rpm packages found in $packages" >&2
	exit 1
fi

mkdir -p "$site/deb/pool" "$site/rpm"
cp "$packages"/*.deb "$site/deb/pool/"
cp "$packages"/*.rpm "$site/rpm/"
cp "$public_key" "$site/leash.asc"
cp "$here/leash.repo" "$here/index.html" "$site/"

cd "$site"
gpg --batch --yes --dearmor <leash.asc >leash.gpg

(
	cd deb
	for arch in amd64 arm64; do
		dir=dists/stable/main/binary-$arch
		mkdir -p "$dir"
		apt-ftparchive --arch "$arch" packages pool >"$dir/Packages"
		gzip -9nkf "$dir/Packages"
	done
	# Written outside dists/stable, or Release would list itself.
	apt-ftparchive \
		-o APT::FTPArchive::Release::Origin=leash \
		-o APT::FTPArchive::Release::Label=leash \
		-o APT::FTPArchive::Release::Suite=stable \
		-o APT::FTPArchive::Release::Codename=stable \
		-o APT::FTPArchive::Release::Components=main \
		-o APT::FTPArchive::Release::Architectures='amd64 arm64' \
		release dists/stable >Release
	mv Release dists/stable/
	cd dists/stable
	gpg --batch --yes --clearsign --output InRelease Release
	gpg --batch --yes --armor --detach-sign --output Release.gpg Release
)

createrepo_c --quiet rpm
gpg --batch --yes --armor --detach-sign --output rpm/repodata/repomd.xml.asc rpm/repodata/repomd.xml

gpgv --keyring ./leash.gpg deb/dists/stable/InRelease
gpgv --keyring ./leash.gpg deb/dists/stable/Release.gpg deb/dists/stable/Release
gpgv --keyring ./leash.gpg rpm/repodata/repomd.xml.asc rpm/repodata/repomd.xml

# At the default level, --checksig accepts an RPM that has no signature.
rpmdb=$(mktemp -d)
trap 'rm -rf "$rpmdb"' EXIT
rpmkeys --dbpath "$rpmdb" --import leash.asc
rpmkeys --dbpath "$rpmdb" --define '_pkgverify_level signature' --checksig rpm/*.rpm
