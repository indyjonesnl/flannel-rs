#!/usr/bin/env bash
# -E (errtrace): propagate the ERR trap into functions/subshells. Without it the
# dump_diagnostics trap below never fires when a command inside a sourced
# function (e.g. k0s_cluster_up's rollout wait) fails — the most common failure
# path — leaving CI with no diagnostics.
set -Eeuo pipefail
VARIANT="${1:?usage: run-k0s.sh <flannel-rs|flannel-rs-hostgw>}"

# shellcheck source=../lib/k0s.sh
source "$(cd "$(dirname "$0")/../lib" && pwd)/k0s.sh"

AGNHOST="registry.k8s.io/e2e-test-images/agnhost:2.47"

dump_diagnostics() {
  echo "================ K0S SMOKE DIAGNOSTICS ($VARIANT) ================"
  kubectl --context "$CTX" get nodes -o wide || true
  kubectl --context "$CTX" get pods -A -o wide || true
  echo "--- recent events ---"
  kubectl --context "$CTX" get events -A --sort-by=.lastTimestamp | tail -40 || true
  echo "--- flannel daemonset logs ---"
  kubectl --context "$CTX" -n kube-flannel logs ds/kube-flannel-ds --tail=80 --all-containers || true
  echo "--- coredns logs ---"
  kubectl --context "$CTX" -n kube-system logs -l k8s-app=kube-dns --tail=40 || true
  echo "--- k0s controller logs ---"
  docker logs --tail=120 flannel-rs-k0s-controller || true
  echo "--- k0s worker logs ---"
  docker logs --tail=120 flannel-rs-k0s-worker-1 || true
  echo "============================================================="
}

trap k0s_cluster_down EXIT
trap dump_diagnostics ERR

k0s_cluster_up "$VARIANT"
docker pull "$AGNHOST"
k0s_import_image "$AGNHOST"

kubectl --context "$CTX" apply -f "$ROOT/tests/smoke/workload.yaml"
kubectl --context "$CTX" rollout status deploy/smoke-server --timeout=300s
kubectl --context "$CTX" rollout status deploy/smoke-client --timeout=300s
kubectl --context "$CTX" -n kube-system rollout status deploy/coredns --timeout=180s

case "$VARIANT" in
  flannel-rs-hostgw) export BACKEND=host-gw ;;
  *) export BACKEND=vxlan ;;
esac
export CTX
bash "$ROOT/tests/smoke/assert.sh"
echo "K0S SMOKE PASSED: $VARIANT"
