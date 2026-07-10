# Dual-stack Test Harness (RED) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a kind-based dual-stack (IPv4+IPv6) vxlan smoke variant whose assertions RED-fail legibly on today's IPv4-only flannel-rs, establishing the acceptance gate for the IPv6 implementation slices to follow.

**Architecture:** A new `flannel-rs-dual` smoke variant reuses the existing kind harness. It brings up a dual-stack cluster (`kind-cluster-dual.yaml`), applies a generated dual `net-conf.json`, and runs `assert.sh` in a new `IPFAMILY=dual` mode that layers IPv6 checks on top of the untouched IPv4 asserts. A CI job runs it allow-fail so the gap is visible without blocking.

**Tech Stack:** bash, kind (v0.31.0, `kindest/node:v1.35.0`), kubectl, docker, GitHub Actions. No Rust changes.

## Global Constraints

- **No `crates/` changes.** This slice touches only `deploy/`, `tests/`, `.github/workflows/`. The cargo gate must be unaffected.
- **Single-stack path stays green and behaviourally unchanged.** `run.sh flannel-rs`, `run.sh flannel-rs-hostgw`, and both `run-k0s.sh` variants must still pass. All new behaviour is gated behind `IPFAMILY=dual` (default `ipv4`).
- **kind + vxlan only.** No k0s-dual, no host-gw-dual in this slice.
- **v6 prefix must be consistent everywhere:** pod IPv6 network is `fd00:10:244::/56` in both `kind-cluster-dual.yaml` (`podSubnet`) and the generated `net-conf.json` (`IPv6Network`). v6 service network is `fd00:10:96::/112`.
- **Node image pinned** to `kindest/node:v1.35.0` (matches `kind-cluster.yaml`).
- **RED-by-design:** the dual run must FAIL with a specific `FAIL:` message naming the missing IPv6 artifact — never crash, hang, or pass.
- **Local prerequisite:** kind dual-stack requires the docker daemon to have IPv6 enabled. On a dev machine, `/etc/docker/daemon.json` must contain `{"ipv6": true, "ip6tables": true, "fixed-cidr-v6": "fd00:dead:beef::/48"}` and docker must be restarted before running the dual variant. (The CI job does this itself — Task 3.)
- **Conventional Commits**; commit at the end of each task. Branch is `002-dual-stack-test-harness`.

---

### Task 1: Dual-stack kind cluster + harness plumbing

Create the dual-stack kind config and teach `cluster.sh` to (a) pick the kind config per variant and (b) generate a dual `net-conf.json` for the `flannel-rs-dual` variant. Deliverable: `cluster_up flannel-rs-dual` stands up a dual-stack cluster whose nodes each receive two PodCIDRs and whose flannel ConfigMap carries the IPv6 keys.

**Files:**
- Create: `deploy/kind-cluster-dual.yaml`
- Modify: `tests/lib/cluster.sh:56-81` (the `cluster_up` function)

**Interfaces:**
- Consumes: nothing new.
- Produces: `cluster_up <variant>` now also accepts `flannel-rs-dual`. As before it sets `MANIFEST` (path to the applied manifest) and uses `CLUSTER_NAME`/`CTX`. Internally it selects a kind config file per variant.

- [ ] **Step 1: Create the dual-stack kind config**

Create `deploy/kind-cluster-dual.yaml`:

```yaml
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
name: flannel-rs
networking:
  disableDefaultCNI: true
  ipFamily: dual
  podSubnet: "10.244.0.0/16,fd00:10:244::/56"
  serviceSubnet: "10.96.0.0/16,fd00:10:96::/112"
# Node image pinned for reproducibility (local + CI). Matches kind-cluster.yaml.
nodes:
  - role: control-plane
    image: kindest/node:v1.35.0
  - role: worker
    image: kindest/node:v1.35.0
  - role: worker
    image: kindest/node:v1.35.0
```

- [ ] **Step 2: Add the dual variant + kind-config selection to `cluster_up`**

In `tests/lib/cluster.sh`, replace the `cluster_up` function body (lines 56-81) with the version below. Changes: a `flannel-rs-dual` case in the `MANIFEST` switch that injects the IPv6 keys via `sed`; a `KIND_CONFIG` variable chosen per variant; the image-load case extended to include `flannel-rs-dual`.

```sh
cluster_up() {
  local variant="${1:?cluster_up: variant required}"
  local kind_config="$ROOT/deploy/kind-cluster.yaml"
  case "$variant" in
    flannel-go) MANIFEST="$ROOT/deploy/flannel-go.yaml" ;;
    flannel-rs) MANIFEST="$ROOT/deploy/flannel-rs.yaml" ;;
    flannel-rs-hostgw)
      # Same image + manifest as flannel-rs, but with net-conf.json's backend
      # switched to host-gw so the daemon boots host-gw from the start.
      MANIFEST="$(mktemp --suffix=-flannel-rs-hostgw.yaml)"
      sed 's/"Type": "vxlan"/"Type": "host-gw"/' "$ROOT/deploy/flannel-rs.yaml" > "$MANIFEST"
      ;;
    flannel-rs-dual)
      # Dual-stack: same image + manifest as flannel-rs, plus the two IPv6 keys
      # injected into net-conf.json. IPv6Network MUST equal kind-cluster-dual's
      # v6 podSubnet (fd00:10:244::/56). Uses the dual-stack kind config.
      MANIFEST="$(mktemp --suffix=-flannel-rs-dual.yaml)"
      sed 's|\("Network": "10.244.0.0/16",\)|\1\n      "EnableIPv6": true,\n      "IPv6Network": "fd00:10:244::/56",|' \
        "$ROOT/deploy/flannel-rs.yaml" > "$MANIFEST"
      kind_config="$ROOT/deploy/kind-cluster-dual.yaml"
      ;;
    *) echo "unknown variant $variant"; exit 2 ;;
  esac

  kind create cluster --config "$kind_config"
  install_cni_bridge
  ensure_bridge_netfilter
  case "$variant" in
    flannel-rs | flannel-rs-hostgw | flannel-rs-dual)
      kind load docker-image flannel-rs:dev --name "$CLUSTER_NAME" ;;
  esac
  kubectl --context "$CTX" apply -f "$MANIFEST"
  kubectl --context "$CTX" -n kube-flannel rollout status ds/kube-flannel-ds --timeout=180s
  kubectl --context "$CTX" wait --for=condition=Ready nodes --all --timeout=180s
  echo "OK: cluster up ($variant)"
}
```

- [ ] **Step 3: Confirm the generated dual manifest is correct**

Run (does not need a cluster):

```bash
cd /home/jones/PhpstormProjects/flannel-rs
sed 's|\("Network": "10.244.0.0/16",\)|\1\n      "EnableIPv6": true,\n      "IPv6Network": "fd00:10:244::/56",|' \
  deploy/flannel-rs.yaml | sed -n '/net-conf.json/,/^kind:/p'
```

Expected output includes:

```
  net-conf.json: |
    {
      "Network": "10.244.0.0/16",
      "EnableIPv6": true,
      "IPv6Network": "fd00:10:244::/56",
      "EnableNFTables": false,
      "Backend": {
        "Type": "vxlan"
      }
    }
```

- [ ] **Step 4: Build the image and bring up the dual-stack cluster**

Requires docker IPv6 enabled locally (see Global Constraints). Run:

```bash
cd /home/jones/PhpstormProjects/flannel-rs
docker build -t flannel-rs:dev .
source tests/lib/cluster.sh
trap cluster_down EXIT
cluster_up flannel-rs-dual
```

Expected: ends with `OK: cluster up (flannel-rs-dual)` (the daemonset rolls out and nodes go Ready — flannel-rs boots fine because it silently ignores the unknown `EnableIPv6`/`IPv6Network` keys).

- [ ] **Step 5: Verify dual-stack kube handed out two PodCIDRs and the ConfigMap carries the IPv6 keys**

Run:

```bash
kubectl --context kind-flannel-rs get nodes -o jsonpath='{range .items[*]}{.metadata.name}{" "}{.spec.podCIDRs}{"\n"}{end}'
kubectl --context kind-flannel-rs -n kube-flannel get cm kube-flannel-cfg -o jsonpath='{.data.net-conf\.json}'
```

Expected: each node line shows a two-element list with one `10.244.x.0/24` and one `fd00:10:244:x::/64`. The ConfigMap output contains `"EnableIPv6": true` and `"IPv6Network": "fd00:10:244::/56"`.

- [ ] **Step 6: Tear down**

```bash
kind delete cluster --name flannel-rs
```

- [ ] **Step 7: Commit**

```bash
cd /home/jones/PhpstormProjects/flannel-rs
git add deploy/kind-cluster-dual.yaml tests/lib/cluster.sh
git commit -m "test(dual-stack): dual-stack kind cluster + flannel-rs-dual harness plumbing"
```

---

### Task 2: RED dual-stack assertions

Wire the `flannel-rs-dual` variant into `run.sh` (export `IPFAMILY=dual`) and add an `IPFAMILY=dual` block to `assert.sh` that verifies IPv6 pod addresses, the `flannel-v6.1` device, IPv6 routes, and IPv6 connectivity — layered on top of the unchanged IPv4 asserts. Deliverable: `run.sh flannel-rs-dual` RED-fails at the first IPv6 check with a legible message; single-stack runs stay green.

**Files:**
- Modify: `tests/smoke/run.sh:50-53` (the `BACKEND` case)
- Modify: `tests/smoke/assert.sh:48-49` (add `IPFAMILY`) and `tests/smoke/assert.sh:92-94` (insert the dual block before `ALL ASSERTS PASSED`)

**Interfaces:**
- Consumes: `cluster_up flannel-rs-dual` from Task 1; env vars `BACKEND` (`vxlan`|`host-gw`) and the new `IPFAMILY` (`ipv4`|`dual`) passed from `run.sh` to `assert.sh`.
- Produces: `assert.sh` honours `IPFAMILY=dual`; on IPv4-only clusters the v4 asserts pass and the dual block exits non-zero with a `FAIL:` message.

- [ ] **Step 1: Export IPFAMILY for the dual variant in `run.sh`**

In `tests/smoke/run.sh`, replace the backend-selection case (lines 50-53) with:

```sh
# Tell the asserts which backend + IP family is active (host-gw has no overlay
# device; dual adds IPv6 assertions on top of the IPv4 ones).
case "$VARIANT" in
  flannel-rs-hostgw) export BACKEND=host-gw IPFAMILY=ipv4 ;;
  flannel-rs-dual)   export BACKEND=vxlan   IPFAMILY=dual ;;
  *)                 export BACKEND=vxlan   IPFAMILY=ipv4 ;;
esac
```

- [ ] **Step 2: Add the `IPFAMILY` default in `assert.sh`**

In `tests/smoke/assert.sh`, immediately after the `BACKEND` line (line 49), add:

```sh
# IP family under test: "ipv4" (default) runs only the v4 asserts; "dual" also
# runs the IPv6 assertions below. Single-stack callers leave this unset.
IPFAMILY="${IPFAMILY:-ipv4}"
```

- [ ] **Step 3: Insert the dual-stack assertion block**

In `tests/smoke/assert.sh`, immediately before the final `echo "ALL ASSERTS PASSED"` (line 94), insert:

```sh
if [ "$IPFAMILY" = "dual" ]; then
  echo "== dual-stack: IPv6 addresses =="
  # status.podIPs is the plural list; the IPv6 entry is the one containing ':'.
  SRV_IP6=$(k get pod "$SRV_POD" -o jsonpath='{.status.podIPs[*].ip}' | tr ' ' '\n' | grep ':' || true)
  [ -n "$SRV_IP6" ] || { echo "FAIL: server pod $SRV_POD has no IPv6 address (status.podIPs) — flannel-rs is IPv4-only"; exit 1; }
  CLI_IP6=$(k get pod "$CLI_POD" -o jsonpath='{.status.podIPs[*].ip}' | tr ' ' '\n' | grep ':' || true)
  [ -n "$CLI_IP6" ] || { echo "FAIL: client pod $CLI_POD has no IPv6 address (status.podIPs) — flannel-rs is IPv4-only"; exit 1; }
  echo "server6=$SRV_IP6 client6=$CLI_IP6"

  echo "== dual-stack: IPv6 PodCIDR + device + route =="
  # spec.podCIDRs is plural in dual-stack; the IPv6 CIDR contains ':'.
  SRV_CIDR6=$(k get node "$SRV_NODE" -o jsonpath='{.spec.podCIDRs[*]}' | tr ' ' '\n' | grep ':' || true)
  [ -n "$SRV_CIDR6" ] || { echo "FAIL: node $SRV_NODE has no IPv6 PodCIDR (spec.podCIDRs)"; exit 1; }
  python3 - "$SRV_IP6" "$SRV_CIDR6" <<'PY'
import sys, ipaddress
ip, cidr = sys.argv[1], sys.argv[2]
assert ipaddress.ip_address(ip) in ipaddress.ip_network(cidr), f"{ip} not in {cidr}"
print(f"OK: {ip} in {cidr}")
PY
  if [ "$BACKEND" != "host-gw" ]; then
    for node in $(k get nodes -o jsonpath='{.items[*].metadata.name}'); do
      docker exec "$node" ip link show flannel-v6.1 >/dev/null 2>&1 \
        || { echo "FAIL: flannel-v6.1 missing on $node"; exit 1; }
    done
  fi
  docker exec "$CLI_NODE" ip -6 route | grep -q "$SRV_CIDR6" \
    || { echo "FAIL: no IPv6 route to $SRV_CIDR6 on $CLI_NODE"; exit 1; }
  echo "OK: IPv6 device + route + pod addresses present"

  echo "== dual-stack: IPv6 cross-node ping =="
  retry 60 k exec "$CLI_POD" -- ping -6 -c3 -W2 "$SRV_IP6"

  echo "== dual-stack: IPv6 cross-node TCP/HTTP =="
  retry 60 k exec "$CLI_POD" -- curl -sS -g --max-time 5 "http://[$SRV_IP6]:80/hostname"

  echo "ALL DUAL-STACK ASSERTS PASSED"
fi
```

- [ ] **Step 4: Run the dual variant and confirm it RED-fails legibly**

Requires docker IPv6 enabled locally. Run:

```bash
cd /home/jones/PhpstormProjects/flannel-rs
docker build -t flannel-rs:dev .
bash tests/smoke/run.sh flannel-rs-dual; echo "EXIT=$?"
```

Expected: the v4 asserts (`assert 1`..`assert 5`) all print `OK`, then the dual block prints `== dual-stack: IPv6 addresses ==` and the run FAILS with exactly:

```
FAIL: server pod smoke-server-... has no IPv6 address (status.podIPs) — flannel-rs is IPv4-only
```

and `EXIT=1`. This is the intended RED. (The `ERR` trap dumps diagnostics — that is expected on a RED run.)

- [ ] **Step 5: Confirm no single-stack regression**

Run both existing kind variants to completion:

```bash
cd /home/jones/PhpstormProjects/flannel-rs
bash tests/smoke/run.sh flannel-rs;        echo "vxlan EXIT=$?"
bash tests/smoke/run.sh flannel-rs-hostgw; echo "hostgw EXIT=$?"
```

Expected: both end with `SMOKE PASSED: ...` and `EXIT=0`. The dual block is skipped (`IPFAMILY=ipv4`), so `assert.sh` behaves exactly as before.

- [ ] **Step 6: Commit**

```bash
cd /home/jones/PhpstormProjects/flannel-rs
git add tests/smoke/run.sh tests/smoke/assert.sh
git commit -m "test(dual-stack): IPv6 assertions for the flannel-rs-dual variant (RED)"
```

---

### Task 3: CI job (allow-fail) with docker IPv6 enablement

Add a `kind dual-stack smoke (flannel-rs-dual)` job to CI that enables IPv6 in the runner's docker daemon, builds the image, and runs the dual variant with `continue-on-error: true` so the RED result is visible without blocking merges.

**Files:**
- Modify: `.github/workflows/ci.yml` (add a new job after the `smoke` job, before `conformance`)

**Interfaces:**
- Consumes: `tests/smoke/run.sh flannel-rs-dual` from Tasks 1-2.
- Produces: a CI job named `kind dual-stack smoke (flannel-rs-dual)` that runs allow-fail.

- [ ] **Step 1: Add the dual-stack smoke job**

In `.github/workflows/ci.yml`, insert the following job immediately after the `smoke:` job block (after line 80, before `  conformance:` at line 82). Indentation is two spaces for the job key:

```yaml
  smoke-dual:
    name: kind dual-stack smoke (flannel-rs-dual)
    needs: test
    runs-on: ubuntu-latest
    timeout-minutes: 25
    # Allow-fail: flannel-rs is IPv4-only today, so this variant RED-fails by
    # design. It documents the dual-stack gap and is the acceptance gate the
    # IPv6 implementation slices turn green. Flip to required in the final slice.
    continue-on-error: true
    steps:
      - uses: actions/checkout@v5

      - name: Install kind and kubectl
        run: |
          curl -fsSLo kind https://kind.sigs.k8s.io/dl/v0.31.0/kind-linux-amd64
          chmod +x kind && sudo mv kind /usr/local/bin/kind
          curl -fsSLo kubectl "https://dl.k8s.io/release/$(curl -fsSL https://dl.k8s.io/release/stable.txt)/bin/linux/amd64/kubectl"
          chmod +x kubectl && sudo mv kubectl /usr/local/bin/kubectl
          kind version && kubectl version --client

      # kind dual-stack needs the docker daemon to route IPv6 and program
      # ip6tables. GH runners don't enable this by default.
      - name: Enable IPv6 in docker
        run: |
          echo '{"ipv6": true, "ip6tables": true, "fixed-cidr-v6": "fd00:dead:beef::/48"}' \
            | sudo tee /etc/docker/daemon.json
          sudo systemctl restart docker
          sudo modprobe ip6_tables || true

      - name: Enable bridge netfilter
        run: |
          sudo modprobe br_netfilter
          sudo sysctl -w net.bridge.bridge-nf-call-iptables=1
          sudo sysctl -w net.bridge.bridge-nf-call-ip6tables=1

      - name: Build flannel-rs image
        run: docker build -t flannel-rs:dev .

      - name: Run dual-stack smoke (flannel-rs-dual)
        run: bash tests/smoke/run.sh flannel-rs-dual
```

- [ ] **Step 2: Validate the workflow YAML**

Run (uses `actionlint` if present, else a YAML parse via python):

```bash
cd /home/jones/PhpstormProjects/flannel-rs
if command -v actionlint >/dev/null 2>&1; then
  actionlint .github/workflows/ci.yml
else
  python3 -c 'import sys,yaml; yaml.safe_load(open(".github/workflows/ci.yml")); print("YAML OK")'
fi
```

Expected: `YAML OK` (or actionlint prints no errors). Confirm the job block parses and `continue-on-error: true` is present under `smoke-dual`.

- [ ] **Step 3: Commit**

```bash
cd /home/jones/PhpstormProjects/flannel-rs
git add .github/workflows/ci.yml
git commit -m "ci(dual-stack): allow-fail kind dual-stack smoke job (RED gate)"
```

---

## Final verification (after all tasks)

- [ ] `bash tests/smoke/run.sh flannel-rs-dual` RED-fails at the IPv6 address assertion with the documented message and `EXIT=1`.
- [ ] `bash tests/smoke/run.sh flannel-rs` and `bash tests/smoke/run.sh flannel-rs-hostgw` both `SMOKE PASSED` / `EXIT=0`.
- [ ] `bash tests/smoke/run-k0s.sh flannel-rs` and `bash tests/smoke/run-k0s.sh flannel-rs-hostgw` both `K0S SMOKE PASSED` (k0s uses the unchanged single-stack path; confirms no cross-harness regression).
- [ ] `git diff --stat main` shows only `deploy/kind-cluster-dual.yaml`, `tests/lib/cluster.sh`, `tests/smoke/run.sh`, `tests/smoke/assert.sh`, `.github/workflows/ci.yml` — no `crates/` files.
- [ ] Open a PR; the `smoke-dual` CI job appears and is visibly RED (allow-fail, does not block).
