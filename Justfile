set shell := ["bash", "-euo", "pipefail", "-c"]

device_host := env_var_or_default("SUPERBIRD_HOST", "thingos.local")

# Run daemon + native 800x480 Slint ThingOS shell locally on macOS/Linux
dev:
    @echo "Starting superbirdd + superbird-shell (800x480 dev window)..."
    cargo run -p superbird-daemon &
    sleep 1
    cargo run -p superbird-shell

# Build all Rust crates for the host machine
build-host:
    cargo build --workspace

# Run unit tests across the Rust workspace and Bun CLI
test:
    cargo test --workspace
    bun test packages/cli

# Build daemon + shell for the Car Thing (aarch64 Linux) into target/aarch64-unknown-linux-gnu/release.
# Apple Silicon: builds natively in an arm64 Linux container (cross can't install its x86_64
# toolchain there). Cargo cache and build dir live in Docker volumes, not in ./target.
build-device:
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]]; then
        docker run --rm --platform linux/arm64 \
            -v "{{justfile_directory()}}:/repo" -w /repo \
            -v thingos-cargo-registry:/usr/local/cargo/registry \
            -v thingos-device-target:/build -e CARGO_TARGET_DIR=/build \
            rust:1-bookworm bash -euo pipefail -c '
                apt-get update -qq
                apt-get install -y -qq pkg-config libfontconfig1-dev libxkbcommon-dev libwayland-dev libfreetype-dev >/dev/null
                cargo build --release --target aarch64-unknown-linux-gnu -p superbird-daemon -p superbird-shell
                out=target/aarch64-unknown-linux-gnu/release
                mkdir -p "$out"
                cp /build/aarch64-unknown-linux-gnu/release/superbirdd /build/aarch64-unknown-linux-gnu/release/superbird-shell "$out/"'
    else
        cross build --release --target aarch64-unknown-linux-gnu -p superbird-daemon -p superbird-shell
    fi

# Fast-iterate: push updated binaries to the Car Thing bandaid partition
push-bandaid: build-device
    scp target/aarch64-unknown-linux-gnu/release/superbirdd root@{{device_host}}:/bandaid/bin/superbirdd.new
    scp target/aarch64-unknown-linux-gnu/release/superbird-shell root@{{device_host}}:/bandaid/bin/superbird-shell.new
    ssh root@{{device_host}} 'mv /bandaid/bin/superbirdd.new /bandaid/bin/superbirdd && mv /bandaid/bin/superbird-shell.new /bandaid/bin/superbird-shell && systemctl restart superbirdd superbird-shell'

# Dump load, memory, GPU/renderer, service state and logs from the device (dev image; needs SSH)
diag:
    ssh root@{{device_host}} sh -s < scripts/device-diag.sh | tee device-diag.txt

# Build all first-party .ctapp bundles into ./dist/
build-apps:
    bun run build:apps

# Build (if given a directory) and hot-install a .ctapp bundle on the device
push-app target:
    bun packages/cli/src/index.ts push {{target}} --host {{device_host}}

# List installed apps on the device
list-apps:
    bun packages/cli/src/index.ts list --host {{device_host}}

# Uninstall an app by UUID from the device
uninstall-app app_id:
    bun packages/cli/src/index.ts uninstall {{app_id}} --host {{device_host}}

# One-time Apple Silicon macOS Yocto Docker volume setup
image-setup:
    docker volume create carthing-yocto
    @echo "Created case-sensitive Docker volume carthing-yocto for bitbake."

# Build full Yocto image (prod) via Docker kas container (no kas-container install needed).
# The image installs the cross-compiled daemon + shell and fails if they are missing.
image-build target="thingos-prod-image": build-device build-apps
    docker run --rm -u root -e USER_ID=1000 -e GROUP_ID=1000 -v "{{justfile_directory()}}:/repo" -v carthing-yocto:/work -w /work -e KAS_WORK_DIR=/work ghcr.io/siemens/kas/kas:4.7 kas build /repo/image/kas/thingos.yml --target {{target}}

# Flash built image over Amlogic mask-rom USB (1b8e:c003 — hold buttons 1+4)
flash image_zip="image/build/tmp/deploy/images/superbird/thingos-prod-image-superbird-flashthing.zip":
    flashthing-cli flash {{image_zip}}
