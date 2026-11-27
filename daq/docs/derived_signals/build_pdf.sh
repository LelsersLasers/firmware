#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEX_FILE="${SCRIPT_DIR}/derived_signals_reference.tex"
OUT_DIR="${SCRIPT_DIR}"

cd "${SCRIPT_DIR}"

if command -v latexmk >/dev/null 2>&1; then
    echo "==> Compiling with local latexmk (pdflatex)..."
    latexmk -pdf -interaction=nonstopmode -halt-on-error "${TEX_FILE}"
elif command -v pdflatex >/dev/null 2>&1; then
    echo "==> Compiling with local pdflatex (2 passes for TOC/refs)..."
    pdflatex -interaction=nonstopmode -halt-on-error "${TEX_FILE}"
    pdflatex -interaction=nonstopmode -halt-on-error "${TEX_FILE}"
elif command -v tectonic >/dev/null 2>&1; then
    echo "==> Compiling with local tectonic..."
    tectonic -X compile "${TEX_FILE}" --outdir "${OUT_DIR}"
elif command -v nix >/dev/null 2>&1; then
    echo "==> Compiling via 'nix shell nixpkgs#texliveMedium' (pdflatex, 2 passes)..."
    nix shell nixpkgs#texliveMedium -c bash -c "
        pdflatex -interaction=nonstopmode -halt-on-error '${TEX_FILE}' &&
        pdflatex -interaction=nonstopmode -halt-on-error '${TEX_FILE}'
    "
else
    echo "error: No LaTeX compiler found (install texlive/pdflatex, latexmk, tectonic, or Nix)." >&2
    exit 1
fi

echo "==> PDF ready at: ${OUT_DIR}/derived_signals_reference.pdf"
