#!/usr/bin/env bash
# scripts/release/check-public-tree.sh — run the flake's checks on the public
# snapshot of <commit> as a published build sees it: a git tree with a
# revision of its own and the SNAPSHOT_OF marker.
#
# WHY. The first 0.2.3 tag was gated with a path-only check.
# A path has no revision, so the flake told the build
# `unreported-dirty-build`, and a build that does not know its source is not
# what the public repository builds: a test that compares two fingerprints
# passed there and failed in the public CI, on the tagged commit, with every
# release lane already green. Here the scratch export becomes a git
# repository with one commit, so the flake has a revision and the tests run
# with it and with the marker, as they do in the public CI.
#
# Run it before the tag, after the gate on the same commit:
#   GUIX_FLAGS="--cores 4" bash scripts/release/check-public-tree.sh <commit>
set -euo pipefail
cd "$(dirname "$0")/../.."
commit=${1:-HEAD}
sha=$(git rev-parse "$commit^{commit}")
work=$(mktemp -d "${TMPDIR:-/tmp}/veles-public-tree.XXXXXX")
trap 'rm -rf "$work"' EXIT

bash scripts/release/export-public.sh "$sha" "$work/tree"
git -C "$work/tree" init -q
git -C "$work/tree" add -A 2>/dev/null
git -C "$work/tree" -c user.name=snapshot -c user.email=snapshot@example.invalid \
    -c commit.gpgsign=false commit -q -m "snapshot of $sha"
rev=$(git -C "$work/tree" rev-parse HEAD)

# What a published build is told about its source, asked of the flake
# itself before anything is built: evaluate the default package and read
# the VELES_SOURCE_REVISION / VELES_SNAPSHOT_OF it carries (flake.scm
# computes them from self-revision and SNAPSHOT_OF; workspace.scm stamps
# them). A tree whose flake reports anything else fails here, before
# the expensive check. The values live in the builder environment; on
# goonix the gnu build system does not forward extra environment
# variables to the derivation (the Nix flake's inherit (sourceStamp)
# has no equivalent here), so they are setenv literals in the builder
# script instead. The ask reads the derivation environment first and
# falls back to those literals in the builder script.
ask=$(cat <<'SCM'
(use-modules (guix store) (guix derivations) (srfi srfi-1)
             (ice-9 ftw) (ice-9 regex) (ice-9 textual-ports)
             ((guix flakes evaluate) #:select (evaluate-flake)))
(define dir (getenv "FLAKE_DIR"))
(define keys '("VELES_SOURCE_REVISION" "VELES_SNAPSHOT_OF"))
;; Memoized over every visited derivation: keying `seen` by the
;; current path only re-walks shared inputs exponentially (the
;; default package's graph never finishes that way).
(define seen (make-hash-table))
(define (builder-script-text drv)
  ;; The builder executable is guile; the script being run is the
  ;; last builder argument.
  (let ((args (derivation-builder-arguments drv)))
    (and (pair? args)
         (let ((last-arg (last args)))
           (and (string? last-arg) (file-exists? last-arg)
                (eq? (stat:type (stat last-arg)) 'regular)
                (call-with-input-file last-arg get-string-all))))))
(define (script-values text)
  (define (grab var)
    (let ((m (string-match (string-append var "\"?\\s*[, ]+\"?([0-9a-f]*)")
                           text)))
      (and m (match:substring m 1))))
  (filter-map (lambda (k)
                (let ((v (grab k))) (and v (cons k v))))
              keys))
(define (walk drv)
  (let ((name (derivation-file-name drv)))
    (if (hash-ref seen name) '()
        (begin
          (hash-set! seen name #t)
          (let* ((env (derivation-builder-environment-vars drv))
                 (from-env (filter-map (lambda (k) (let ((v (assoc k env))) (and v (cons k (cdr v))))) keys))
                 (inputs (map derivation-input-derivation (derivation-inputs drv))))
            (append from-env
                    (if (= (length from-env) (length keys))
                        '()
                        (let ((text (builder-script-text drv)))
                          (if text (script-values text) '())))
                    (append-map walk inputs)))))))
(with-store store
  (let* ((drv (evaluate-flake store dir 'packages 'default #:graft? #f))
         (found (walk drv)))
    (for-each (lambda (k) (format #t "~a=~a\n" k (or (assoc-ref found k) "MISSING"))) keys)))
SCM
)
told=$(printf '%s\n' "$ask" > "$work/ask.scm"
  env -u LD_LIBRARY_PATH -u NIX_STORE -u PYTHONPATH FLAKE_DIR="$work/tree" \
    guix repl -- "$work/ask.scm" 2>"$work/ask.err" || {
      echo "check-public-tree: asking the flake failed:" >&2; cat "$work/ask.err" >&2; exit 1; })
told_rev=$(printf '%s\n' "$told" | sed -n 's/^VELES_SOURCE_REVISION=//p' | head -n 1)
told_of=$(printf '%s\n' "$told" | sed -n 's/^VELES_SNAPSHOT_OF=//p' | head -n 1)
[ "$told_rev" = "$rev" ] || {
    echo "check-public-tree: the build is told revision '$told_rev'; the tree is $rev" >&2
    exit 1
}
[ "$told_of" = "$sha" ] || {
    echo "check-public-tree: the build is told it is a snapshot of '$told_of'; it was exported from $sha" >&2
    exit 1
}
echo "check-public-tree: $sha exported as $rev; running the flake's checks on it"
# shellcheck disable=SC2086
guix flake check --keep-going ${GUIX_FLAGS:-} --directory="$work/tree"
echo "check-public-tree: the public tree of $sha passes as a published build"
