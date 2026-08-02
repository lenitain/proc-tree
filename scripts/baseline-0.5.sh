#!/usr/bin/env bash
# RUN-00/01 baseline: one-command reproducible behavior record for proc-tree.
#
# Usage:  bash scripts/baseline-0.5.sh
# Scope:  read-only checks against the baseline + RUN-01 feature layout.
#         Known failures are reported, not fatal, so this script is CI-safe
#         and machine-portable.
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
    if "$@" >/tmp/baseline-0.5-$$.log 2>&1; then
        record "$name" 0
    else
        record "$name" 1
        echo "      last log lines for $name:"
        tail -4 "/tmp/baseline-0.5-$$.log" | sed 's/^/      /'
    fi
}

echo "== proc-tree baseline on $(uname -srm), $(rustc --version) =="

run "build"            cargo build
run "test-default"     cargo test
run "test-compat_0_5"  cargo test --features compat_0_5
run "test-no-default"  cargo test --no-default-features
run "fmt"              cargo fmt --all -- --check
run "clippy"           cargo clippy --all-targets -- -D warnings
run "clippy-compat"    cargo clippy --all-targets --features compat_0_5 -- -D warnings
run "doc"              cargo doc --no-deps
run "doc-compat"       cargo doc --no-deps --features compat_0_5

# Core dependency tree must be empty under --no-default-features (ADR-002).
# Only the shipped (non-dev) section is checked; dev-dependencies (bench/
# test tooling) are excluded.
cargo tree --no-default-features 2>&1 | sed '/\[dev-dependencies\]/,$d' >/tmp/baseline-0.5-$$.log
if grep -Eq 'libc|serde|proc-connector|tokio|async' /tmp/baseline-0.5-$$.log; then
    record "core-dep-tree-clean" 1
else
    record "core-dep-tree-clean" 0
fi

# Package contents: tests/ and CHANGELOG must be inside the published crate.
if cargo package --allow-dirty --list >/tmp/baseline-0.5-$$.log 2>&1; then
    if grep -q '^tests/' /tmp/baseline-0.5-$$.log; then
        record "package-includes-tests" 0
    else
        record "package-includes-tests" 1
    fi
    if grep -q '^CHANGELOG.md' /tmp/baseline-0.5-$$.log; then
        record "package-includes-changelog" 0
    else
        record "package-includes-changelog" 1
    fi
else
    record "package-includes-tests" 1
    record "package-includes-changelog" 1
fi

run "package-verify"   cargo package --allow-dirty

rm -f "/tmp/baseline-0.5-$$.log"

echo
echo "== summary: $PASS passed, $FAIL failed =="
if [ "$FAIL" -gt 0 ]; then
    printf 'known failures: %s\n' "${FAILED[*]}"
    echo "(known-failure classification: docs/RELEASE-CHECKLIST.md)"
fi
exit 0
