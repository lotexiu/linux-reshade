#!/usr/bin/env python3
"""Imprime os avisos de licença do que vai dentro dos pacotes: o ReShade FX (no fx2spv), os cabeçalhos do SPIR-V, o SPIRV-Tools e cada crate
Rust ligado ao programa e à layer, com o texto da licença que veio no crate. Usa o `cargo metadata` do Cargo.lock; roda na raiz do projeto."""
import json, pathlib, subprocess, sys

TARGET = "x86_64-unknown-linux-gnu"
meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version=1", "--locked", "--filter-platform", TARGET]))
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
# Só o que é ligado de fato: a partir dos crates do projeto, pelas dependências normais (sem as de teste e de build).
pending, linked = list(meta["workspace_members"]), set()
while pending:
    crate = pending.pop()
    if crate in linked:
        continue
    linked.add(crate)
    pending += [d["pkg"] for d in nodes[crate]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
crates = sorted((packages[c] for c in linked - set(meta["workspace_members"])), key=lambda p: (p["name"], p["version"]))

def section(title, body):
    print("=" * 100, title, "=" * 100, body.strip(), "", sep="\n")

print("O linux-reshade não é um projeto oficial do ReShade nem é afiliado a ele. Os pacotes incluem código e arquivos de terceiros, com estas licenças.\n")
root = pathlib.Path(".")
section("ReShade FX (o compilador de efeitos, dentro do fx2spv) - BSD-3-Clause - https://github.com/crosire/reshade", (root / "third_party/reshade/LICENSE.md").read_text())
headers = next(p for p in (root / "third_party/spirv-headers").glob("LICENSE*"))
section("SPIRV-Headers (dentro do fx2spv) - https://github.com/KhronosGroup/SPIRV-Headers", headers.read_text())
section("SPIRV-Tools (spirv-opt e spirv-val) - Apache-2.0 - https://github.com/KhronosGroup/SPIRV-Tools", pathlib.Path("/usr/share/doc/spirv-tools/copyright").read_text())
section("ReShade.fxh - CC0-1.0 - https://github.com/crosire/reshade-shaders", "Dedicado ao domínio público pelos autores (https://creativecommons.org/publicdomain/zero/1.0/).")
# As bibliotecas do GTK que vão no AppImage têm os avisos em usr/share/doc, postos pelo linuxdeploy.
missing, texts = [], {}
for p in crates:
    files = sorted(f for f in pathlib.Path(p["manifest_path"]).parent.iterdir() if f.is_file() and f.name.lower().startswith(("license", "licence", "copying", "copyright", "notice", "unlicense")))
    text = "\n\n".join(f.read_text(errors="replace").strip() for f in files)
    if not text:
        missing.append(p)
    texts.setdefault(text, []).append(p)
for text, users in texts.items():
    if text:
        section("\n".join(f'{p["name"]} {p["version"]} - {p["license"]} - {p["repository"] or ""}' for p in users), text)
section("Crates sem o texto da licença no pacote (vale a licença declarada)", "\n".join(f'{p["name"]} {p["version"]} - {p["license"]} - {", ".join(p["authors"])} - {p["repository"] or ""}' for p in missing) or "nenhum")
undeclared = [p["name"] for p in crates if not p["license"]]
if undeclared:
    sys.exit(f"crates sem licença declarada: {undeclared}")
print(f"{len(crates)} crates", file=sys.stderr)
