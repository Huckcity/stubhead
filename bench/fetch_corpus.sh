#!/usr/bin/env bash
# Gather a public .sav/.zsav/.por corpus for the SAV judge.
#
# Sources:
#   * PSPP and ReadStat test data already vendored under bench/tools/
#   * GitHub code search (extension:sav / extension:zsav) via `gh api`
#   * Harvard Dataverse file search (public survey archive)
#   * Zenodo records whose files include .sav
#
# The corpus lives in bench/corpus/sav (gitignored); this script never commits
# data. It is idempotent: existing files are left alone, invalid downloads are
# discarded, files larger than SAV_MAX_BYTES (default 5 MB) are skipped.
#
# Usage: bench/fetch_corpus.sh [target-number-of-sav-files]

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="${SAV_CORPUS:-$ROOT/bench/corpus/sav}"
TOOLS="$ROOT/bench/tools"
MAX_BYTES="${SAV_MAX_BYTES:-5000000}"
TARGET="${1:-${SAV_TARGET:-320}}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

mkdir -p "$DEST/pspp" "$DEST/readstat" "$DEST/github" "$DEST/dataverse" "$DEST/zenodo"

is_sav() {
    [ -s "$1" ] || return 1
    case "$(head -c 4 "$1" | od -An -tx1 | tr -d ' \n')" in
        24464c32|24464c33) return 0 ;;
    esac
    return 1
}

is_por() {
    [ -s "$1" ] && head -c 2048 "$1" | grep -aq 'SPSS PORT FILE'
}

count() {
    find "$DEST" -type f \( -iname '*.sav' -o -iname '*.zsav' -o -iname '*.por' \) | wc -l
}

save_valid() { # candidate, destination
    if is_sav "$1" || is_por "$1"; then
        mv -f "$1" "$2"
        return 0
    fi
    rm -f "$1"
    return 1
}

slug() { # string -> filesystem-safe stem
    printf '%s' "$1" | tr -c 'A-Za-z0-9._-' '_' | cut -c1-80
}

# ---------------------------------------------------------------- local data
echo "== local fixtures"
while IFS= read -r -d '' file; do
    base="$(basename "$file")"
    ext="${base##*.}"
    ext="$(printf '%s' "$ext" | tr 'A-Z' 'a-z')"
    case "$ext" in
        sav|zsav) dir="$DEST/pspp" ;;
        por) dir="$DEST/pspp" ;;
        *) continue ;;
    esac
    hash="$(printf '%s' "$file" | sha1sum | cut -c1-8)"
    stem="$(slug "${base%.*}")"
    out="$dir/${hash}_${stem}.${ext}"
    [ -e "$out" ] || cp "$file" "$out"
done < <(find "$TOOLS/pspp" "$TOOLS/readstat" -type f \
    \( -iname '*.sav' -o -iname '*.zsav' -o -iname '*.por' \) \
    -size "-${MAX_BYTES}c" -print0 2>/dev/null)

# ---------------------------------------------------------- GitHub code search
if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
    echo "== GitHub code search"
    list="$TMP/github.tsv"
    : > "$list"
    queries=(
        'extension:sav size:<1000000 spss'
        'extension:sav size:<5000000 survey'
        'extension:sav size:<200000'
        'extension:sav size:200000..1000000'
        'extension:sav size:1000000..5000000'
        'extension:zsav size:<5000000'
    )
    for q in "${queries[@]}"; do
        gh api -X GET search/code -f q="$q" -f per_page=100 --paginate 2>/dev/null \
            | jq -r '.items[]? | [.repository.full_name, .path, .url] | @tsv' >> "$list" || true
    done
    sort -u "$list" -o "$list"
    n=0
    while IFS=$'\t' read -r repo path url; do
        [ -n "${repo:-}" ] || continue
        base="$(basename "$path")"
        ext="${base##*.}"
        ext="$(printf '%s' "$ext" | tr 'A-Z' 'a-z')"
        case "$ext" in
            sav|zsav|por) ;;
            *) continue ;;
        esac
        hash="$(printf '%s/%s' "$repo" "$path" | sha1sum | cut -c1-10)"
        stem="$(slug "${base%.*}")"
        out="$DEST/github/${hash}_${stem}.${ext}"
        [ -e "$out" ] && continue
        ref="${url##*ref=}"
        [ -n "$ref" ] || continue
        cand="$TMP/candidate"
        if curl -sfL --max-time 45 --max-filesize "$MAX_BYTES" \
            "https://raw.githubusercontent.com/${repo}/${ref}/${path}" -o "$cand"; then
            if save_valid "$cand" "$out"; then
                n=$((n + 1))
                if [ $((n % 25)) -eq 0 ]; then
                    echo "   downloaded $n GitHub files ($(count) total)"
                fi
            fi
        fi
        [ "$(count)" -ge "$TARGET" ] && break
    done < "$list"
else
    echo "!! gh is unavailable or not authenticated; skipping GitHub search" >&2
fi

[ "$(count)" -ge "$TARGET" ] || {
    # ------------------------------------------------------- Harvard Dataverse
    # Search is rate limited aggressively; keep the candidate list next to the
    # corpus so a rerun resumes where the previous one stopped.
    echo "== Harvard Dataverse"
    list="$DEST/../dataverse-candidates.tsv"
    if [ ! -s "$list" ]; then
        for start in $(seq 0 100 2300); do
            curl -sfG --max-time 45 "https://dataverse.harvard.edu/api/search" \
                --data-urlencode 'q=".sav"' \
                --data-urlencode 'type=file' \
                --data-urlencode 'per_page=100' \
                --data-urlencode "start=$start" 2>/dev/null \
                | jq -r --argjson max "$MAX_BYTES" \
                    '.data.items[]?
                     | select((.name | ascii_downcase | endswith(".sav"))
                              and (.size_in_bytes < $max))
                     | [.file_id, .size_in_bytes, .name] | @tsv' >> "$list" || true
            sleep 1
        done
        sort -u "$list" -o "$list" 2>/dev/null || true
    fi
    sort -u "$list" -o "$list"
    n=0
    while IFS=$'\t' read -r id size name; do
        [ -n "${id:-}" ] || continue
        stem="$(slug "${name%.*}")"
        out="$DEST/dataverse/${id}_${stem}.sav"
        [ -e "$out" ] && continue
        cand="$TMP/candidate"
        if curl -sfL --max-time 60 --max-filesize "$MAX_BYTES" \
            "https://dataverse.harvard.edu/api/access/datafile/${id}" -o "$cand"; then
            if save_valid "$cand" "$out"; then
                n=$((n + 1))
                [ $((n % 20)) -eq 0 ] && echo "   downloaded $n Dataverse files ($(count) total)"
            fi
        fi
        [ "$(count)" -ge "$TARGET" ] && break
    done < "$list"
}

[ "$(count)" -ge "$TARGET" ] || {
    # --------------------------------------------------------------- Zenodo
    echo "== Zenodo"
    for page in 1 2 3 4 5 6 7 8 9 10; do
        curl -sf --max-time 45 "https://zenodo.org/api/records?q=.sav&size=100&page=${page}" 2>/dev/null \
            | jq -r --argjson max "$MAX_BYTES" \
                '.hits.hits[]?.files[]?
                 | select((.key | ascii_downcase | endswith(".sav")) and (.size < $max))
                 | [.key, (.size|tostring), .links.self] | @tsv' >> "$TMP/zenodo.tsv" || true
        [ "$(count)" -ge "$TARGET" ] && break
    done
    if [ -s "$TMP/zenodo.tsv" ]; then
        sort -u "$TMP/zenodo.tsv" -o "$TMP/zenodo.tsv"
        while IFS=$'\t' read -r key size url; do
            [ -n "${url:-}" ] || continue
            hash="$(printf '%s' "$url" | sha1sum | cut -c1-10)"
            stem="$(slug "${key%.*}")"
            out="$DEST/zenodo/${hash}_${stem}.sav"
            [ -e "$out" ] && continue
            cand="$TMP/candidate"
            if curl -sfL --max-time 90 --max-filesize "$MAX_BYTES" "$url" -o "$cand"; then
                save_valid "$cand" "$out" || true
            fi
            [ "$(count)" -ge "$TARGET" ] && break
        done < "$TMP/zenodo.tsv"
    fi
}

# OSF has no public file-extension search endpoint (`/v2/search/` returns 404
# for files and `/v2/files/` has no global listing), so OSF-hosted files that
# are not already on GitHub cannot be discovered here. Deep links from known
# projects can be added by dropping files into bench/corpus/sav manually.

echo
echo "corpus: $DEST"
echo "  .sav  : $(find "$DEST" -type f -iname '*.sav' | wc -l)"
echo "  .zsav : $(find "$DEST" -type f -iname '*.zsav' | wc -l)"
echo "  .por  : $(find "$DEST" -type f -iname '*.por' | wc -l)"
echo "  total : $(count) files, $(du -sh "$DEST" | cut -f1)"
[ "$(find "$DEST" -type f -iname '*.sav' | wc -l)" -ge "$TARGET" ] \
    && echo "target met ($TARGET .sav files)" \
    || echo "warning: fewer than $TARGET .sav files" >&2
