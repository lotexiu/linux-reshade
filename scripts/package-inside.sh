#!/usr/bin/env bash
# A parte de dentro do scripts/package.sh: roda no contêiner Ubuntu 24.04, em /work/src (a fonte do commit), com a layer já compilada em
# /work/target-layer. Deixa os pacotes em /out. Não é para rodar solto.
set -euo pipefail
say() { printf '\033[1;36m--\033[0m %s\n' "$*"; }
export CARGO_TARGET_DIR=/work/target-app
LAYER=/work/target-layer/release/liblinux_reshade_layer.so
NAME=linux-reshade; ARCH=x86_64
VERSION="$(awk -F'"' '/^version/{print $2; exit}' Cargo.toml)"

say "programa"
cargo build --release --locked -p linux-reshade-control -p linux-reshade-gui
say "fx2spv"
mkdir -p /work/third_party /work/build; ln -sfn /work/third_party third_party; ln -sfn /work/build build
tools/fx2spv/build.sh
# shellcheck source=../tools/fx2spv/deps.sh
. tools/fx2spv/deps.sh
SLIM=third_party/reshade-shaders-slim
if [ "$(git -C $SLIM rev-parse HEAD 2>/dev/null)" != "$SHADERS_SLIM_COMMIT" ]; then
  rm -rf "$SLIM"; git init -q "$SLIM"; git -C $SLIM fetch -q --depth 1 "$SHADERS_URL" "$SHADERS_SLIM_COMMIT"; git -C $SLIM checkout -q FETCH_HEAD
fi
grep -q 'SPDX-License-Identifier: CC0-1.0' $SLIM/Shaders/ReShade.fxh || { echo "package: o ReShade.fxh fixado não é mais CC0" >&2; exit 1; }

say "avisos de licença"
python3 scripts/third-party-notices.py > /work/TERCEIROS.txt

say "a árvore do programa"
# A mesma em todos os pacotes: bin/, lib/ e share/ juntos, em qualquer pasta (ver install::packaged_resources).
TREE=/work/tree; rm -rf $TREE; mkdir -p $TREE/bin $TREE/lib $TREE/share/$NAME/$SLIM/Shaders $TREE/share/doc/$NAME
install -m755 $CARGO_TARGET_DIR/release/lrpanel $CARGO_TARGET_DIR/release/lrctl build/fx2spv/fx2spv /usr/bin/spirv-opt /usr/bin/spirv-val $TREE/bin/
install -m755 $LAYER $TREE/lib/
cp -r effects $TREE/share/$NAME/
install -m644 $SLIM/Shaders/ReShade.fxh $TREE/share/$NAME/$SLIM/Shaders/
install -m644 /work/TERCEIROS.txt packaging/LEIAME.txt $TREE/share/doc/$NAME/
[ ! -f LICENSE ] || install -m644 LICENSE $TREE/share/doc/$NAME/
scripts/check-glibc.sh 2.31 $TREE/lib/liblinux_reshade_layer.so
scripts/check-glibc.sh 2.39 $TREE/bin/*
rm -f /out/*
stamp() { find "$1" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +; }

say ".tar.gz"
DIR=$NAME-$VERSION-$ARCH; rm -rf /work/tar; mkdir -p /work/tar; cp -r $TREE /work/tar/$DIR; install -m644 packaging/LEIAME.txt /work/tar/$DIR/
install -m644 packaging/linux-reshade.svg /work/tar/$DIR/share/$NAME/
stamp /work/tar
tar -C /work/tar --sort=name --owner=0 --group=0 --numeric-owner -cf - $DIR | gzip -n9 > /out/$DIR.tar.gz

# .deb e .rpm: a árvore inteira em /usr/lib/linux-reshade, com atalhos em /usr/bin (o programa acha o resto pelo caminho real dele).
ROOTFS=/work/rootfs; rm -rf $ROOTFS; mkdir -p $ROOTFS/usr/lib/$NAME $ROOTFS/usr/bin $ROOTFS/usr/share/applications $ROOTFS/usr/share/icons/hicolor/scalable/apps $ROOTFS/usr/share/doc
cp -r $TREE/. $ROOTFS/usr/lib/$NAME/; mv $ROOTFS/usr/lib/$NAME/share/doc/$NAME $ROOTFS/usr/share/doc/; rmdir $ROOTFS/usr/lib/$NAME/share/doc
ln -s ../lib/$NAME/bin/lrpanel $ROOTFS/usr/bin/lrpanel; ln -s ../lib/$NAME/bin/lrctl $ROOTFS/usr/bin/lrctl
install -m644 packaging/linux-reshade.desktop $ROOTFS/usr/share/applications/; install -m644 packaging/linux-reshade.svg $ROOTFS/usr/share/icons/hicolor/scalable/apps/
desktop-file-validate $ROOTFS/usr/share/applications/linux-reshade.desktop
SUMMARY="ReShade-compatible Vulkan layer and control panel for Linux games"
URL=https://github.com/lotexiu/linux-reshade
LICENSE_TAG="$(sed -n 's/^license *= *"\(.*\)"/\1/p' Cargo.toml | head -n 1)"

say ".deb"
DEB=/work/deb; rm -rf $DEB; mkdir -p $DEB/debian; cp -r $ROOTFS $DEB/pkg; mkdir -p $DEB/pkg/DEBIAN
printf 'Source: %s\n\nPackage: %s\nArchitecture: amd64\n' $NAME $NAME > $DEB/debian/control
DEPS="$(cd $DEB && dpkg-shlibdeps -O --ignore-missing-info pkg/usr/lib/$NAME/bin/* pkg/usr/lib/$NAME/lib/*.so 2>/dev/null | sed -n 's/^shlibs:Depends=//p')"
cat > $DEB/pkg/DEBIAN/control <<C
Package: $NAME
Version: $VERSION
Architecture: amd64
Maintainer: linux-reshade <noreply@github.com>
Installed-Size: $(du -sk --exclude=DEBIAN $DEB/pkg | cut -f1)
Depends: $DEPS
Recommends: libvulkan1
Section: games
Priority: optional
Homepage: $URL
Description: $SUMMARY
 Runs ReShade FX effects (.fx) in Vulkan games, and in Windows games through
 Proton (DXVK and VKD3D), with a GTK 4 control panel and a command line tool.
 Not affiliated with ReShade.
C
stamp $DEB/pkg
dpkg-deb --root-owner-group -Zxz --build $DEB/pkg /out/${NAME}_${VERSION}_amd64.deb >/dev/null

say ".rpm"
RPM=/work/rpm; rm -rf $RPM; mkdir -p $RPM
cat > $RPM/$NAME.spec <<C
Name: $NAME
Version: ${VERSION%%-*}
Release: ${RPM_RELEASE:-1}
Summary: $SUMMARY
License: ${LICENSE_TAG:-LicenseRef-Undeclared}
URL: $URL
Recommends: vulkan-loader
%global _build_id_links none
%global __os_install_post %{nil}
%global debug_package %{nil}
%global __provides_exclude_from ^/usr/lib/$NAME/.*
%global _use_source_date_epoch_as_buildtime 1
%description
Runs ReShade FX effects (.fx) in Vulkan games, and in Windows games through
Proton (DXVK and VKD3D), with a GTK 4 control panel and a command line tool.
Not affiliated with ReShade.
%install
cp -a $ROOTFS/. %{buildroot}/
%files
/usr/bin/lrpanel
/usr/bin/lrctl
/usr/lib/$NAME
/usr/share/applications/linux-reshade.desktop
/usr/share/icons/hicolor/scalable/apps/linux-reshade.svg
%doc /usr/share/doc/$NAME
C
stamp $ROOTFS
rpmbuild -bb --quiet --target x86_64 --define "_topdir $RPM" --define "_rpmdir $RPM/out" --define "_build_name_fmt %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" $RPM/$NAME.spec
cp $RPM/out/*.rpm /out/

say "extensão Flatpak da layer"
# O painel instala esta extensão sozinho ao ligar um jogo Flatpak; o arquivo é para quem prefere instalar à mão.
for runtime in ${FLATPAK_RUNTIMES:-24.08 25.08 26.08}; do
  EXT=org.freedesktop.Platform.VulkanLayer.linux_reshade; F=/work/flatpak/$runtime; rm -rf $F; mkdir -p $F
  $TREE/bin/lrctl flatpak export-extension $runtime $F/ext >/dev/null
  flatpak build-export --runtime --timestamp="$(date -u -d "@$SOURCE_DATE_EPOCH" +%FT%TZ)" $F/repo $F/ext $runtime >/dev/null
  flatpak build-bundle --runtime $F/repo /out/$NAME-$VERSION-flatpak-layer-$runtime.flatpak $EXT $runtime
done

say "AppImage"
LINUX_RESHADE_TREE=$TREE LINUX_RESHADE_GLIBC_MAX=2.39 LINUX_RESHADE_LAYER_GLIBC_MAX=2.31 LINUX_RESHADE_APPIMAGE_TOOLS=/tools scripts/appimage.sh --strict
cp dist/$NAME-$VERSION-$ARCH.AppImage /out/

(cd /out && sha256sum -- * > SHA256SUMS)
