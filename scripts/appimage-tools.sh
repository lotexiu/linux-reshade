# Ferramentas do AppImage fixadas por versão + sha256. Lido por scripts/appimage.sh;
# sem efeito ao ser lido (só variáveis e funções), para poder ser testado sozinho
# (scripts/test-appimage-tools.sh).
#
# Os hashes foram calculados dos arquivos realmente baixados destas URLs em 2026-12-22.
# Ao trocar uma versão: baixe o arquivo novo, confira `sha256sum` e atualize versão e hash
# juntos — nunca um sem o outro. Download que não bate com o hash falha fechado (não executa).
LINUXDEPLOY_VERSION="1-alpha-20251107-1"
APPIMAGETOOL_VERSION="1.9.1"
LINUXDEPLOY_PLUGIN_GTK_COMMIT="87d45fbe85bfcb31d885c4c66baba34b26443997"

# appimage_arch: arquitetura do AppImage a partir da máquina (não hardcoded).
appimage_arch() {
  case "$(uname -m)" in
    x86_64|amd64) echo x86_64 ;;
    aarch64|arm64) echo aarch64 ;;
    *) echo "appimage: arquitetura $(uname -m) sem ferramenta fixada (x86_64/aarch64)" >&2; return 1 ;;
  esac
}

# tool_pin <ferramenta> <arch>: imprime "<nome-do-arquivo> <url> <sha256>".
tool_pin() {
  case "$1:$2" in
    linuxdeploy:x86_64)
      echo "linuxdeploy-x86_64.AppImage https://github.com/linuxdeploy/linuxdeploy/releases/download/$LINUXDEPLOY_VERSION/linuxdeploy-x86_64.AppImage c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d" ;;
    linuxdeploy:aarch64)
      echo "linuxdeploy-aarch64.AppImage https://github.com/linuxdeploy/linuxdeploy/releases/download/$LINUXDEPLOY_VERSION/linuxdeploy-aarch64.AppImage 620095110d693282b8ebeb244a95b5e911cf8f65f76c88b4b47d16ae6346fcff" ;;
    appimagetool:x86_64)
      echo "appimagetool-x86_64.AppImage https://github.com/AppImage/appimagetool/releases/download/$APPIMAGETOOL_VERSION/appimagetool-x86_64.AppImage ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0" ;;
    appimagetool:aarch64)
      echo "appimagetool-aarch64.AppImage https://github.com/AppImage/appimagetool/releases/download/$APPIMAGETOOL_VERSION/appimagetool-aarch64.AppImage f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158" ;;
    linuxdeploy-plugin-gtk:*)
      echo "linuxdeploy-plugin-gtk.sh https://raw.githubusercontent.com/linuxdeploy/linuxdeploy-plugin-gtk/$LINUXDEPLOY_PLUGIN_GTK_COMMIT/linuxdeploy-plugin-gtk.sh 2e5ca25dd35816e963f37f4e98479c928eea841dc75aed1314cb6cccee136207" ;;
    *) echo "appimage: sem pin para $1/$2" >&2; return 1 ;;
  esac
}

# verify_sha256 <arquivo> <sha256-esperado>: falha (sem apagar nada) se não bater.
verify_sha256() {
  local actual
  actual="$(sha256sum "$1" | awk '{print $1}')"
  if [ "$actual" != "$2" ]; then
    echo "appimage: sha256 de $1 não bate (esperado $2, veio $actual); não vou executar" >&2
    return 1
  fi
}

# fetch_pinned <ferramenta> <arch> <pasta>: baixa (se preciso), confere o hash sempre e
# imprime o caminho. Arquivo já presente com hash errado é erro, não é reusado nem trocado
# em silêncio: apague-o à mão se a troca foi de propósito.
fetch_pinned() {
  local name url sha dest tmp
  read -r name url sha <<EOF2
$(tool_pin "$1" "$2")
EOF2
  dest="$3/$name"
  if [ ! -f "$dest" ]; then
    echo "baixando $name ($url)" >&2
    tmp="$dest.part"
    rm -f "$tmp"
    curl -fsSL -o "$tmp" "$url"
    verify_sha256 "$tmp" "$sha" || { rm -f "$tmp"; return 1; }
    chmod +x "$tmp"
    mv "$tmp" "$dest"
  else
    verify_sha256 "$dest" "$sha" || return 1
    chmod +x "$dest"
  fi
  printf '%s\n' "$dest"
}
