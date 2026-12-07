# Nodyn build and install recipes, following COSMIC project conventions.

appid := 'io.threenine.Nodyn'
applet-id := appid + '.Applet'

rootdir := ''
prefix := '/usr'
base-dir := absolute_path(clean(rootdir / prefix))
cargo-target-dir := env('CARGO_TARGET_DIR', 'target')

bin-dir := base-dir / 'bin'
desktop-dir := base-dir / 'share' / 'applications'
icon-dst := base-dir / 'share' / 'icons' / 'hicolor' / 'scalable' / 'apps' / appid + '.svg'

default: build-release

# Builds each binary on its own, so the applet does not pick up the app's `wgpu` feature
# through workspace feature unification.
build-debug *args:
    cargo build -p nodyn-applet {{args}}
    cargo build -p nodyn-app {{args}}

build-release *args: (build-debug '--release' args)

build-vendored *args: vendor-extract (build-release '--frozen --offline' args)

# Clippy with warnings as errors, as CI runs it.
check *args:
    cargo clippy --workspace --all-targets {{args}} -- -D warnings

fmt:
    cargo fmt --all

test *args:
    cargo test --workspace {{args}}

run-app *args:
    env RUST_BACKTRACE=full cargo run -p nodyn-app {{args}}

run-applet *args:
    env RUST_BACKTRACE=full cargo run -p nodyn-applet {{args}}

install:
    install -Dm0755 {{ cargo-target-dir / 'release' / 'nodyn' }} {{ bin-dir / 'nodyn' }}
    install -Dm0755 {{ cargo-target-dir / 'release' / 'nodyn-applet' }} {{ bin-dir / 'nodyn-applet' }}
    install -Dm0644 resources/{{appid}}.desktop {{ desktop-dir / appid + '.desktop' }}
    install -Dm0644 resources/{{applet-id}}.desktop {{ desktop-dir / applet-id + '.desktop' }}
    install -Dm0644 resources/icons/hicolor/scalable/apps/{{appid}}.svg {{icon-dst}}

uninstall:
    rm -f {{ bin-dir / 'nodyn' }} {{ bin-dir / 'nodyn-applet' }}
    rm -f {{ desktop-dir / appid + '.desktop' }} {{ desktop-dir / applet-id + '.desktop' }}
    rm -f {{icon-dst}}

vendor:
    mkdir -p .cargo
    cargo vendor --sync Cargo.toml | head -n -1 > .cargo/config.toml
    echo 'directory = "vendor"' >> .cargo/config.toml
    tar pcf vendor.tar vendor
    rm -rf vendor

vendor-extract:
    rm -rf vendor
    tar pxf vendor.tar

clean:
    cargo clean
