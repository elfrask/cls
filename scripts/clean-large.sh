#!/usr/bin/env bash
# Limpia los directorios de build grandes de CLS preservando clx/clxr.
#
# Por defecto borra los `target-*` aislados y deja intacto `target/`.
# Sin --force es un dry-run.
#
# Uso:
#   scripts/clean-large.sh                  # dry-run
#   scripts/clean-large.sh --force          # borra target-* y guarda clx/clxr
#   scripts/clean-large.sh --force --include-main --include-caches
#
# Opciones:
#   -f, --force             Ejecutar la limpieza
#   --include-main          Borrar también target/
#   --include-caches        Borrar ~/.cache/cls, .cls-cache y .cls-types
#   --keep-dir <dir>        Dónde guardar clx/clxr (default: tools/bin)
#   -h, --help              Esta ayuda

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FORCE=0
INCLUDE_MAIN=0
INCLUDE_CACHES=0
KEEP_DIR="$ROOT/tools/bin"

usage() {
    sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -f|--force) FORCE=1 ;;
        --include-main) INCLUDE_MAIN=1 ;;
        --include-caches) INCLUDE_CACHES=1 ;;
        --keep-dir)
            shift
            if [[ $# -eq 0 ]]; then
                echo "Error: --keep-dir requiere un directorio" >&2
                exit 2
            fi
            KEEP_DIR="$1"
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Opción desconocida: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
    shift
done

targets=()
for d in "$ROOT"/target*; do
    [[ -e "$d" ]] || continue
    [[ -d "$d" ]] || continue
    base="$(basename "$d")"
    if [[ "$base" == "target" && "$INCLUDE_MAIN" -eq 0 ]]; then
        continue
    fi
    targets+=("$d")
done

cache_paths=()
if [[ "$INCLUDE_CACHES" -eq 1 ]]; then
    for c in "$HOME/.cache/cls" "$ROOT/.cls-cache" "$ROOT/.cls-types"; do
        [[ -e "$c" ]] && cache_paths+=("$c")
    done
fi

if [[ ${#targets[@]} -eq 0 && ${#cache_paths[@]} -eq 0 ]]; then
    echo "No hay directorios target-* para limpiar en $ROOT"
    exit 0
fi

human_kb() {
    local kb="$1"
    awk -v kb="$kb" 'BEGIN {
        if (kb >= 1024*1024) printf "%.2f GB", kb/1024/1024;
        else if (kb >= 1024) printf "%.1f MB", kb/1024;
        else printf "%d KB", kb;
    }'
}

total_kb=0

echo "CLS clean-large"
echo "  repo: $ROOT"
if [[ "$FORCE" -eq 1 ]]; then
    echo "  modo: BORRAR"
else
    echo "  modo: DRY-RUN (usá --force para borrar)"
fi
echo

if [[ ${#targets[@]} -gt 0 ]]; then
    echo "Directorios de build:"
    for d in "${targets[@]}"; do
        kb="$(du -sk "$d" 2>/dev/null | awk '{print $1}')"
        [[ -n "$kb" ]] || kb=0
        total_kb=$((total_kb + kb))
        printf "  %-28s %10s\n" "$(basename "$d")" "$(human_kb "$kb")"
    done
    echo
fi

if [[ ${#cache_paths[@]} -gt 0 ]]; then
    echo "Cachés:"
    for c in "${cache_paths[@]}"; do
        kb="$(du -sk "$c" 2>/dev/null | awk '{print $1}')"
        [[ -n "$kb" ]] || kb=0
        total_kb=$((total_kb + kb))
        printf "  %-60s %10s\n" "$c" "$(human_kb "$kb")"
    done
    echo
fi

# Buscar el clx/clxr más reciente antes de borrar.
bin_names=(clx clxr clx.exe clxr.exe)
saved_names=()
saved_srcs=()
saved_sizes=()

for name in "${bin_names[@]}"; do
    candidates=()
    for d in "${targets[@]}" "$ROOT/target" "$ROOT/target-parity"; do
        for profile in debug release; do
            p="$d/$profile/$name"
            [[ -f "$p" ]] && candidates+=("$p")
        done
    done
    cargo_bin="$HOME/.cargo/bin/$name"
    [[ -f "$cargo_bin" ]] && candidates+=("$cargo_bin")

    if [[ ${#candidates[@]} -gt 0 ]]; then
        latest="$(ls -t "${candidates[@]}" 2>/dev/null | head -n 1 || true)"
        if [[ -n "$latest" ]]; then
            saved_names+=("$name")
            saved_srcs+=("$latest")
            saved_sizes+=("$(du -k "$latest" 2>/dev/null | awk '{print $1}')")
        fi
    fi
done

if [[ ${#saved_names[@]} -gt 0 ]]; then
    echo "Ejecutables que se preservan en $KEEP_DIR:"
    for i in "${!saved_names[@]}"; do
        printf "  %-10s %10s  %s\n" \
            "${saved_names[$i]}" \
            "$(human_kb "${saved_sizes[$i]:-0}")" \
            "${saved_srcs[$i]}"
    done
    echo
else
    echo "Aviso: no encontré clx/clxr para preservar."
    echo
fi

echo "Espacio a liberar: $(human_kb "$total_kb")"
echo

if [[ "$FORCE" -eq 0 ]]; then
    echo "Dry-run: no se borró nada. Repetí con --force para ejecutar."
    exit 0
fi

if [[ ${#saved_names[@]} -gt 0 ]]; then
    mkdir -p "$KEEP_DIR"
    for i in "${!saved_names[@]}"; do
        dest="$KEEP_DIR/${saved_names[$i]}"
        cp -f "${saved_srcs[$i]}" "$dest"
        echo "Guardado: $dest"
    done
    echo
fi

for d in "${targets[@]}"; do
    echo "Borrando $d..."
    rm -rf "$d"
done

for c in "${cache_paths[@]}"; do
    echo "Borrando $c..."
    rm -rf "$c"
done

echo
echo "Listo. Espacio liberado: $(human_kb "$total_kb")"
if [[ ${#saved_names[@]} -gt 0 ]]; then
    echo "Ejecutables conservados en: $KEEP_DIR"
fi
