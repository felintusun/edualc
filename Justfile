# Warte's tasks: `just` lists the common ones, `just --list --unsorted` or `Justfile` shows
# the packaging and CI recipes too.

default:
    @just --list

# The image decoder's tests confine a helper with nothing open but the standard streams, which
# refuses to run with more, so tests start with what a shell left open past them closed. Windows
# has no such descriptors to close, nor `os.sysconf`.
with_standard_streams_only := if os_family() == "unix" { "python3 -c 'import os, sys; os.closerange(3, os.sysconf(\"SC_OPEN_MAX\")); os.execvp(sys.argv[1], sys.argv[1:])'" } else { "" }

# --- Run & install ---

[doc('Build and start Warte from this checkout.')]
[group('run')]
[positional-arguments]
run *args:
    #!/usr/bin/env nu
    def --wrapped main [...args] { nu dev/run.nu window ...$args }

[private]
[positional-arguments]
run-release *args:
    #!/usr/bin/env nu
    def --wrapped main [...args] { nu dev/run.nu window --release ...$args }

[doc('Start Warte apart from your running daemon and settings (under target/apart).')]
[group('run')]
[positional-arguments]
try *args:
    #!/usr/bin/env nu
    def --wrapped main [...args] { nu dev/run.nu window --apart ...$args }

[doc('Follow the daemon log (`just log --apart` for `just try`).')]
[group('run')]
[positional-arguments]
log *args:
    #!/usr/bin/env nu
    def --wrapped main [...args] { nu dev/run.nu log ...$args }

[doc('Install warten and warte-speech from this checkout into ~/.cargo/bin.')]
[group('run')]
install:
    cargo install --locked --path crates/slint
    cargo install --locked --path crates/speech

# --- Check ---

[doc('Fast single-crate loop: fmt, ast-grep, clippy, tests.')]
[group('check')]
[arg('package', pattern='warte-core|warte-host|warten', help='the package')]
feedback package filter="":
    cargo fmt
    ast-grep scan --report-style short
    cargo clippy --locked --quiet -p {{package}} --all-targets --message-format short -- -D warnings
    {{with_standard_streams_only}} cargo test --locked --quiet -p {{package}} {{filter}}

[doc('Run ast-grep rules alone (no build).')]
[group('check')]
scan:
    ast-grep scan --report-style short

[doc('Format check, ast-grep, clippy (workspace, server, speech), present-gen, and docs.')]
[group('check')]
lint: fmt-check && doc
    ast-grep test
    ast-grep scan
    cargo clippy --locked --all-targets -- -D warnings
    cargo run --locked --quiet -p present-gen -- --check
    cargo clippy --locked -p warte-server --features server --all-targets -- -D warnings
    cargo clippy --locked -p warte-speech --all-targets -- -D warnings

[doc('Clippy on the wasm32 browser builds.')]
[group('check')]
lint-wasm:
    cargo clippy --locked -p warte-core -p warten --target wasm32-unknown-unknown -- -D warnings -A dead_code
    cargo clippy --locked -p warte-server --features web --target wasm32-unknown-unknown -- -D warnings -A dead_code

[doc('Run workspace, server and speech tests.')]
[group('check')]
test:
    {{with_standard_streams_only}} cargo test --locked --quiet
    cargo test --locked --quiet -p warte-server --features server
    cargo test --locked --quiet -p warte-speech

[doc('Run the Android app on an emulator against a wartend of its own (Podman, /dev/kvm).')]
[group('check')]
android-testbox:
    cargo build --locked -p warte-server --features server
    cargo run --locked --quiet -p testbox-android -- host

[doc('Run every CI check locally.')]
[group('check')]
check: fmt-check lint lint-wasm test deny audit workflows packaging-check images-check licences-check

# --- Write / generate ---

[doc('Format Rust (and Nickel if installed) sources.')]
[group('write')]
fmt:
    cargo fmt
    if command -v nickel >/dev/null 2>&1; then nickel format dist/*.ncl; fi

[doc('Regenerate presentation models from ui/types.slint and ui/state.slint.')]
[group('write')]
present:
    cargo run --locked --quiet -p present-gen

[doc('Regenerate assets/warten.1 and assets/wartend.1 from the CLI definitions.')]
[group('write')]
manual:
    cargo test --locked write_the_manual -- --ignored
    cargo test --locked -p warte-server --features server write_the_manual -- --ignored

[doc('Regenerate every checked-in generated file.')]
[group('write')]
regenerate: present licences manual kept

[doc('Pin the workflows to the CI images images.yml last built on main, or to the digests given as image=sha256:….')]
[group('write')]
images-pin *pins:
    nu ci/images.nu pin {{pins}}
    git diff --stat -- .github/workflows

# --- Private CI, packaging, and release plumbing (still callable by name) ---

[private]
fmt-check:
    cargo fmt --check

[private]
doc:
    cargo doc --locked --workspace --no-deps --document-private-items

[private]
deny:
    cargo deny check

[private]
audit:
    cargo audit

[private]
workflows *options:
    zizmor --persona auditor {{options}} .github

[private]
packaging-check:
    nu dist/build.nu check

[private]
images-check:
    nu ci/images.nu check

[private]
licences:
    cargo about generate --workspace --features warte-server/server about.hbs > THIRD_PARTY_LICENSES.md
    cargo test --locked add_the_grammars_licenses_to_the_report -- --ignored

[private]
licences-check: licences
    git diff --exit-code THIRD_PARTY_LICENSES.md

[private]
kept:
    nu dist/build.nu write-kept

[private]
release-checksum:
    nu dist/build.nu release-checksum
    git diff -- dist/releases.json dist/aur/warte/PKGBUILD

[private]
windows-checksum:
    nu dist/build.nu windows-checksum
    git diff -- dist/releases.json bucket

[private]
[arg('format', pattern='deb|rpm|tarball|zip|installer-source|installer', help='which package')]
package format:
    nu dist/build.nu {{format}}

[private]
check-linked:
    nu dist/build.nu check-linked

[private]
in-image image +recipe:
    nu ci/images.nu run {{image}} {{recipe}}

[private]
release-build:
    #!/usr/bin/env nu
    cargo build --release --locked
    dx bundle --locked -p warte-server --fullstack @client --platform web --profile web @server --platform server --release
    cp target/dx/wartend/release/web/server target/release/wartend
    # dx gives every Linux build a RUNPATH for libraries bundled beside it, and wartend has none.
    patchelf --remove-rpath target/release/wartend
    rm -rf target/release/public
    cp -r target/dx/wartend/release/web/public target/release/public

[private]
demo site="target/site":
    #!/usr/bin/env nu
    let locked = cargo metadata --locked --format-version 1 | from json | get packages | where name == "wasm-bindgen" | first | get version
    let installed = wasm-bindgen --version | split row " " | last
    if $locked != $installed {
        error make { msg: $"wasm-bindgen ($installed) installed, ($locked) locked: cargo install --locked wasm-bindgen-cli --version ($locked)" }
    }
    cargo build --locked -p warten --profile web --target wasm32-unknown-unknown
    wasm-bindgen --target web --no-typescript --remove-name-section --out-dir {{site}} --out-name warte target/wasm32-unknown-unknown/web/warten.wasm
    cp web/index.html ...(glob web/fonts/*-OFL.txt) {{site}}
    cp assets/io.github.felintusun.warte.svg $"{{site}}/warte.svg"
