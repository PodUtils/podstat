#!/bin/sh
# SPDX-License-Identifier: 0BSD
# Build, stamp, index, sum, and verify podstat release assets.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
workflow=${RELEASE_WORKFLOW:-release.yml}

die() {
    echo "release-assets: $*" >&2
    exit 1
}

podcrates_tools() {
    tools=${RELEASE_TOOLS:-${RUNNER_TEMP:-${TMPDIR:-/tmp}}/podcrates-release-tools}
    pins=$root/images/pod-release.toml
    arch=$(uname -m)
    vars=$(python3 -I - "$pins" "$arch" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as f:
    p = tomllib.load(f)
print(f"pr_version={p['version']} pr_commit={p['commit']} pr_script={p['script_sha256']} pr_bin={p['sha256'][sys.argv[2]]}")
PY
    ) || die "$pins: missing pin for $arch"
    eval "$vars"
    mkdir -p "$tools"
    if ! printf '%s  %s\n' "$pr_script" "$tools/release-index.py" | sha256sum -c --status - 2>/dev/null; then
        sh "$root/scripts/retry.sh" curl -qfsSLo "$tools/release-index.py" \
            "https://raw.githubusercontent.com/PodUtils/podcrates/$pr_commit/scripts/release-index.py" >&2
        printf '%s  %s\n' "$pr_script" "$tools/release-index.py" | sha256sum -c --status - || die "release-index.py SHA-256 mismatch"
    fi
    if ! printf '%s  %s\n' "$pr_bin" "$tools/pod-release" | sha256sum -c --status - 2>/dev/null; then
        sh "$root/scripts/retry.sh" curl -qfsSLo "$tools/pod-release" \
            "https://github.com/PodUtils/podcrates/releases/download/v$pr_version/pod-release-$arch-unknown-linux-musl" >&2
        printf '%s  %s\n' "$pr_bin" "$tools/pod-release" | sha256sum -c --status - || die "pod-release SHA-256 mismatch"
    fi
    chmod 0755 "$tools/pod-release"
    echo "$tools"
}

[ $# -ge 1 ] || die "usage: release-assets.sh tools|binaries|man|installer|index|sums|check|verify ..."
cmd=$1
shift

case "$cmd" in
    tools)
        : "${ZIG_VERSION:?}" "${ZIG_SHA256:?}" "${ZIGBUILD_VERSION:?}"
        tmp=${RUNNER_TEMP:-${TMPDIR:-/tmp}}
        sh "$root/scripts/retry.sh" rustup toolchain install
        mkdir -p "$tmp/zig"
        sh "$root/scripts/fetch-zig.sh" "$ZIG_VERSION" "$ZIG_SHA256" "$tmp/zig.tar.xz"
        tar -xJf "$tmp/zig.tar.xz" -C "$tmp/zig"
        [ -z "${GITHUB_PATH:-}" ] || echo "$tmp/zig/zig-x86_64-linux-$ZIG_VERSION" >> "$GITHUB_PATH"
        sh "$root/scripts/retry.sh" cargo install --locked --quiet cargo-zigbuild --version "$ZIGBUILD_VERSION"
        ;;
    binaries)
        target=$1
        dist=$2
        mkdir -p "$dist"
        dist=$(cd "$dist" && pwd)
        cd "$root"
        SOURCE_DATE_EPOCH=$(git log -1 --format=%ct HEAD)
        export SOURCE_DATE_EPOCH
        if [ "$target" = "aarch64-unknown-linux-musl" ]; then
            echo 'int main(void){return 0;}' | zig cc -target aarch64-linux-musl -x c - -o /tmp/zig-warm && rm -f /tmp/zig-warm
        fi
        cargo zigbuild --locked --release --target "$target" -p podstat
        bin="$root/target/$target/release/podstat"
        sh "$root/scripts/check-static.sh" "$bin"
        out="$dist/podstat-$target"
        cp "$bin" "$out"
        chmod 0755 "$out"
        (cd "$dist" && sha256sum "podstat-$target" > "podstat-$target.sha256")
        if [ "$target" = "x86_64-unknown-linux-musl" ]; then
            "$out" man --roff > "$dist/podstat.1"
            (cd "$dist" && sha256sum "podstat.1" > "podstat.1.sha256")
        fi
        ;;
    installer)
        version=$1
        dist=$2
        dist=$(cd "$dist" && pwd)
        python3 -I "$root/scripts/install/pins.py" stamp "$root/scripts/install/podstat.sh" \
            --version "$version" --assets "$dist" --out "$dist/podstat-install.sh"
        chmod 0755 "$dist/podstat-install.sh"
        (cd "$dist" && sha256sum "podstat-install.sh" > "podstat-install.sh.sha256")
        ;;
    index)
        version=$1
        dist=$2
        dist=$(cd "$dist" && pwd)
        tools=$(podcrates_tools)
        (
            cd "$dist"
            set --
            for f in *; do
                case "$f" in *.sha256 | SHA256SUMS | SHA256SUMS.sigstore.json | release-index.json) continue ;; esac
                [ -f "$f" ] && set -- "$@" "$f"
            done
            [ $# -gt 0 ] || die "$dist holds no asset"
            commit=$(git -C "$root" rev-parse HEAD)
            date=$(git -C "$root" log -1 --format=%ct HEAD)
            python3 -I "$tools/release-index.py" \
                --project "${GITHUB_REPOSITORY:-PodUtils/podstat}" \
                --version "v$version" \
                --dir . \
                --date "$date" \
                --commit "$commit" \
                --workflow "$workflow" \
                --out release-index.json "$@"
        )
        echo "release-index.json: v$version, $(grep -c '"sha256"' "$dist/release-index.json") files"
        ;;
    sums)
        dist=$1
        dist=$(cd "$dist" && pwd)
        (
            cd "$dist"
            rm -f SHA256SUMS SHA256SUMS.sigstore.json
            set --
            for f in *; do
                case "$f" in *.sha256) continue ;; esac
                [ -f "$f" ] && set -- "$@" "$f"
            done
            [ $# -gt 0 ] || die "$dist holds no asset"
            sha256sum -- "$@" > SHA256SUMS.part
            mv -f SHA256SUMS.part SHA256SUMS
            sha256sum -c --quiet SHA256SUMS
        )
        ;;
    check)
        dist=$1
        tools=$(podcrates_tools)
        "$tools/pod-release" sums --all "$dist"
        ;;
    verify)
        tag=$1
        dist=$2
        tools=$(podcrates_tools)
        "$tools/pod-release" verify \
            --repo "${GITHUB_REPOSITORY:-PodUtils/podstat}" \
            --workflow "$workflow" \
            --tag "$tag" \
            --all \
            "$dist"
        ;;
    *)
        die "unknown subcommand $cmd"
        ;;
esac
