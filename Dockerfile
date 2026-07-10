FROM rust:1-bookworm AS build
# Build static musl binaries (like the release workflow). The CNI plugins are
# copied out of the image onto each node and exec'd by that node's kubelet — so
# they must run on distros with no glibc. kind nodes are Debian (glibc), but k0s
# nodes are Alpine (musl); a glibc-dynamic plugin fails there with a bogus
# "exec: not found" (missing /lib64/ld-linux). Static musl runs on both.
# musl-tools provides musl-gcc for the `ring` C build (kube -> rustls -> ring).
ARG RUST_TARGET=x86_64-unknown-linux-musl
RUN apt-get update && apt-get install -y --no-install-recommends musl-tools \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add "$RUST_TARGET"
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --release --target "$RUST_TARGET" \
    -p flanneld -p cni-host-local -p cni-flannel -p cni-bridge -p cni-portmap

FROM debian:bookworm-slim
ARG RUST_TARGET=x86_64-unknown-linux-musl
# iptables ships both iptables-legacy and iptables-nft binaries on bookworm;
# flanneld picks the one matching kube-proxy's active backend at runtime.
RUN apt-get update && apt-get install -y --no-install-recommends iproute2 ca-certificates iptables \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/${RUST_TARGET}/release/flanneld /usr/local/bin/flanneld
# Rust CNI plugins (meta-plugin + IPAM), installed onto each node by the DaemonSet.
COPY --from=build /src/target/${RUST_TARGET}/release/host-local /opt/cni/bin/host-local
COPY --from=build /src/target/${RUST_TARGET}/release/flannel /opt/cni/bin/flannel
COPY --from=build /src/target/${RUST_TARGET}/release/bridge /opt/cni/bin/bridge
COPY --from=build /src/target/${RUST_TARGET}/release/portmap /opt/cni/bin/portmap
ENTRYPOINT ["/usr/local/bin/flanneld"]
