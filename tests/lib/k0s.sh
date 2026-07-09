#!/usr/bin/env bash
# Shared k0s-in-Docker cluster bring-up / teardown for flannel-rs tests.
# Source this file, then call k0s_cluster_up <variant> / k0s_cluster_down.
#
# Exposes (set by k0s_cluster_up, usable by callers):
#   CLUSTER_NAME  - Docker container prefix/name (k0s)
#   CTX           - kubectl context (k0s)
#   KUBECONFIG    - kubeconfig path for the k0s cluster
#   ROOT          - repo root
#
# Sourcing scripts are expected to run under `set -euo pipefail`.

CLUSTER_NAME="k0s"
CTX="k0s"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
K0S_COMPOSE="$ROOT/deploy/k0s-compose.yaml"
K0S_WORK_DIR="${TMPDIR:-/tmp}/flannel-rs-k0s"
K0S_CNI_BIN_DIR="$K0S_WORK_DIR/cni-bin"
K0S_WORKER_TOKEN_FILE="$K0S_WORK_DIR/worker-token"
KUBECONFIG="$K0S_WORK_DIR/kubeconfig"
export KUBECONFIG K0S_WORKER_TOKEN_FILE K0S_CNI_BIN_DIR

CNI_VER="v1.6.2"
CNI_TGZ="cni-plugins-linux-amd64-${CNI_VER}.tgz"
CNI_SHA256="b8e811578fb66023f90d2e238d80cec3bdfca4b44049af74c374d4fae0f9c090"

k0s_compose() {
  docker compose -f "$K0S_COMPOSE" "$@"
}

retry_until() {
  local timeout="$1"; shift
  local deadline=$((SECONDS + timeout))
  until "$@"; do
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "FAIL: \`$*\` did not succeed within ${timeout}s"
      return 1
    fi
    sleep 3
  done
}

k0s_nodes() {
  docker ps --filter 'name=^/flannel-rs-k0s-(controller|worker-[0-9]+)$' --format '{{.Names}}'
}

wait_for_k0s_nodes() {
  local expected="${1:?wait_for_k0s_nodes: expected count required}"
  local timeout="${2:?wait_for_k0s_nodes: timeout required}"
  local deadline=$((SECONDS + timeout))
  local count
  while true; do
    count="$(k0s_nodes | wc -l)"
    if [ "$count" -ge "$expected" ]; then
      return 0
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "FAIL: expected $expected k0s containers, found $count"
      return 1
    fi
    sleep 3
  done
}

k0s_import_image() {
  local image="${1:?k0s_import_image: image required}"
  local node
  for node in $(k0s_nodes); do
    retry_until 180 docker exec "$node" k0s ctr version
    docker save "$image" | docker exec -i "$node" k0s ctr images import -
  done
  echo "OK: imported $image into k0s containerd on all nodes"
}

install_cni_loopback() {
  local tmp; tmp="$(mktemp -d)"
  curl -fsSL -o "$tmp/$CNI_TGZ" \
    "https://github.com/containernetworking/plugins/releases/download/${CNI_VER}/${CNI_TGZ}"
  echo "${CNI_SHA256}  $tmp/$CNI_TGZ" | sha256sum -c - \
    || { echo "FAIL: CNI plugins checksum mismatch"; rm -rf "$tmp"; exit 1; }
  tar -xzf "$tmp/$CNI_TGZ" -C "$tmp" ./loopback
  mkdir -p "$K0S_CNI_BIN_DIR"
  cp "$tmp/loopback" "$K0S_CNI_BIN_DIR/loopback"
  chmod +x "$K0S_CNI_BIN_DIR/loopback"
  rm -rf "$tmp"
  echo "OK: CNI loopback installed on all k0s nodes"
}

k0s_export_kubeconfig() {
  docker exec flannel-rs-k0s-controller k0s kubeconfig admin > "$KUBECONFIG"
  sed -i -E 's#server: https://[^:]+:6443#server: https://localhost:6443#' "$KUBECONFIG"
  kubectl --kubeconfig "$KUBECONFIG" config rename-context "$(kubectl --kubeconfig "$KUBECONFIG" config current-context)" "$CTX" >/dev/null 2>&1 || true
  kubectl --kubeconfig "$KUBECONFIG" config use-context "$CTX" >/dev/null
}

k0s_manifest_for_variant() {
  local variant="${1:?k0s_manifest_for_variant: variant required}"
  case "$variant" in
    flannel-rs) MANIFEST="$ROOT/deploy/flannel-rs.yaml" ;;
    flannel-rs-hostgw)
      MANIFEST="$(mktemp --suffix=-flannel-rs-hostgw.yaml)"
      sed 's/"Type": "vxlan"/"Type": "host-gw"/' "$ROOT/deploy/flannel-rs.yaml" > "$MANIFEST"
      ;;
    *) echo "unknown k0s variant $variant"; exit 2 ;;
  esac
}

k0s_cluster_up() {
  local variant="${1:?k0s_cluster_up: variant required}"
  k0s_manifest_for_variant "$variant"

  mkdir -p "$K0S_WORK_DIR"
  mkdir -p "$K0S_CNI_BIN_DIR"
  : > "$K0S_WORKER_TOKEN_FILE"

  k0s_compose up -d k0s-controller
  retry_until 180 docker exec flannel-rs-k0s-controller k0s kubectl get --raw=/readyz
  docker exec flannel-rs-k0s-controller k0s token create --role=worker > "$K0S_WORKER_TOKEN_FILE"
  k0s_compose up -d k0s-worker-1

  wait_for_k0s_nodes 2 180
  k0s_import_image flannel-rs:dev
  install_cni_loopback
  k0s_export_kubeconfig

  kubectl --context "$CTX" apply -f "$MANIFEST"
  kubectl --context "$CTX" -n kube-flannel rollout status ds/kube-flannel-ds --timeout=180s
  kubectl --context "$CTX" wait --for=condition=Ready nodes --all --timeout=240s
  kubectl --context "$CTX" taint nodes --all node-role.kubernetes.io/control-plane- >/dev/null 2>&1 || true
  kubectl --context "$CTX" taint nodes --all node-role.kubernetes.io/master- >/dev/null 2>&1 || true
  echo "OK: k0s cluster up ($variant)"
}

k0s_cluster_down() {
  k0s_compose down -v --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$K0S_WORK_DIR"
}
