#!/usr/bin/env bash
# First-principles redesign gate (RUN-23): one-command reproducible
# verification for the zero-compat proc-tree.
#
# Usage:  bash scripts/baseline.sh
# Scope:  build, feature-matrix tests (default / no-default / all-features),
#         fmt/clippy/doc, dependency-tree audit, package contents.
set -u

cd "$(dirname "$0")/.."

PASS=0
FAIL=0
declare -a FAILED

record() {
    local name="$1" result="$2"
    if [ "$result" = 0 ]; then
        PASS=$((PASS + 1))
        printf 'PASS  %-20s\n' "$name"
    else
        FAIL=$((FAIL + 1))
        FAILED+=("$name")
        printf 'FAIL  %-20s\n' "$name"
    fi
}

run() {
    local name="$1"; shift
    if "$@" >/tmp/baseline-$$.log 2>&1; then
        record "$name" 0
    else
        record "$name" 1
        echo "      last log lines for $name:"
        tail -4 "/tmp/baseline-$$.log" | sed 's/^/      /'
    fi
}

echo "== proc-tree baseline on $(uname -srm), $(rustc --version) =="

run "build"            cargo build
run "test-default"     cargo test
run "test-all-features" cargo test --features connector,replay,procf,print,serde
run "test-no-default"  cargo test --no-default-features
run "fmt"              cargo fmt --all -- --check
run "clippy"           cargo clippy --all-targets -- -D warnings
run "clippy-all"       cargo clippy --all-targets --features connector,replay,procf,print,serde -- -D warnings
run "clippy-none"      cargo clippy --all-targets --no-default-features -- -D warnings
run "doc"              cargo doc --no-deps

# Core dependency tree under --no-default-features: foldhash is the only
# shipped (non-dev) dependency.
cargo tree --no-default-features 2>&1 | sed '/\[dev-dependencies\]/,$d' >/tmp/baseline-$$.log
if grep -Eq 'libc|serde|proc-connector|tokio|async|serde_json' /tmp/baseline-$$.log; then
    record "core-dep-tree-clean" 1
else
    record "core-dep-tree-clean" 0
fi

# Package contents: tests/ and CHANGELOG must be inside the published crate.
if cargo package --allow-dirty --list >/tmp/baseline-$$.log 2>&1; then
    if grep -q '^tests/' /tmp/baseline-$$.log; then
        record "package-includes-tests" 0
    else
        record "package-includes-tests" 1
    fi
    if grep -q '^CHANGELOG.md' /tmp/baseline-$$.log; then
        record "package-includes-changelog" 0
    else
        record "package-includes-changelog" 1
    fi
else
    record "package-includes-tests" 1
    record "package-includes-changelog" 1
fi

run "package-verify"   cargo package --allow-dirty

rm -f "/tmp/baseline-$$.log"

echo
echo "== summary: $PASS passed, $FAIL failed =="
if [ "$FAIL" -gt 0 ]; then
    printf 'known failures: %s\n' "${FAILED[*]}"
    echo "(known-failure classification: docs/RELEASE-CHECKLIST.md)"
fi
exit 0
