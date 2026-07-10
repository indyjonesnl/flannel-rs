#!/usr/bin/env bash
set -euo pipefail
CTX="${CTX:-kind-flannel-rs}"
k() { kubectl --context "$CTX" "$@"; }

# Retry a command until it succeeds or the window elapses. Network state
# (routes, ARP/fdb, kube-proxy/CoreDNS programming) converges asynchronously and
# is slower on contended CI runners; the assert must still ultimately succeed —
# this only tolerates first-attempt races, it does not weaken what is verified.
retry() {
  local timeout="$1"; shift
  local deadline=$((SECONDS + timeout))
  local attempt=1
  until "$@"; do
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "FAIL: \`$*\` did not succeed within ${timeout}s"
      return 1
    fi
    echo "  (attempt $attempt failed; retrying...)"
    attempt=$((attempt + 1))
    sleep 3
  done
}

# HTTP GET from inside a node container. kind nodes ship curl; k0s nodes are
# Alpine and ship only BusyBox wget. Use whichever is present so the same
# assertion works on both harnesses.
node_http() {
  local node="$1" url="$2"
  docker exec "$node" sh -c \
    'if command -v curl >/dev/null 2>&1; then exec curl -sS --max-time 5 "$0"; fi; exec wget -q -O - -T 5 "$0"' \
    "$url"
}

echo "== wait for workloads =="
k rollout status deploy/smoke-server --timeout=120s
k rollout status deploy/smoke-client --timeout=120s

SRV_POD=$(k get pod -l app=smoke-server -o jsonpath='{.items[0].metadata.name}')
CLI_POD=$(k get pod -l app=smoke-client -o jsonpath='{.items[0].metadata.name}')
SRV_IP=$(k get pod "$SRV_POD" -o jsonpath='{.status.podIP}')
SRV_NODE=$(k get pod "$SRV_POD" -o jsonpath='{.spec.nodeName}')
CLI_NODE=$(k get pod "$CLI_POD" -o jsonpath='{.spec.nodeName}')

echo "server=$SRV_POD@$SRV_NODE ip=$SRV_IP  client=$CLI_POD@$CLI_NODE"
[ "$SRV_NODE" != "$CLI_NODE" ] || { echo "FAIL: pods co-located"; exit 1; }

# Backend selected by the harness (vxlan default; host-gw has no overlay device).
BACKEND="${BACKEND:-vxlan}"
# IP family under test: "ipv4" (default) runs only the v4 asserts; "dual" also
# runs the IPv6 assertions below. Single-stack callers leave this unset.
IPFAMILY="${IPFAMILY:-ipv4}"
echo "== assert 1: pod IP in node PodCIDR + device + routes (backend=$BACKEND) =="
for node in $(k get nodes -o jsonpath='{.items[*].metadata.name}'); do
  # Plain `ip link show` (no -d): k0s nodes run BusyBox iproute, which has no
  # -d/--details flag and would fail the presence check even when the device
  # exists. Presence is all this asserts; -d added nothing.
  if [ "$BACKEND" = "host-gw" ]; then
    # host-gw routes directly, with no overlay device.
    if docker exec "$node" ip link show flannel.1 >/dev/null 2>&1; then
      echo "FAIL: flannel.1 unexpectedly present on $node (host-gw uses no overlay)"; exit 1
    fi
  else
    docker exec "$node" ip link show flannel.1 >/dev/null 2>&1 \
      || { echo "FAIL: flannel.1 missing on $node"; exit 1; }
  fi
done
SRV_CIDR=$(k get node "$SRV_NODE" -o jsonpath='{.spec.podCIDR}')
python3 - "$SRV_IP" "$SRV_CIDR" <<'PY'
import sys, ipaddress
ip, cidr = sys.argv[1], sys.argv[2]
assert ipaddress.ip_address(ip) in ipaddress.ip_network(cidr), f"{ip} not in {cidr}"
print(f"OK: {ip} in {cidr}")
PY
docker exec "$CLI_NODE" ip route | grep -q "$SRV_CIDR" \
  || { echo "FAIL: no route to $SRV_CIDR on $CLI_NODE"; exit 1; }
echo "OK: route + device present"

echo "== assert 2: cross-node ping =="
retry 60 k exec "$CLI_POD" -- ping -c3 -W2 "$SRV_IP"

echo "== assert 3: cross-node TCP/HTTP =="
retry 60 k exec "$CLI_POD" -- curl -sS --max-time 5 "http://$SRV_IP:80/hostname"

echo "== assert 4: ClusterIP service =="
retry 90 k exec "$CLI_POD" -- curl -sS --max-time 5 "http://smoke-server:80/hostname"

echo "== assert 5: hostPort (portmap DNAT) =="
k rollout status deploy/hostport-server --timeout=120s
HP_POD=$(k get pod -l app=hostport-server -o jsonpath='{.items[0].metadata.name}')
HP_NODE=$(k get pod "$HP_POD" -o jsonpath='{.spec.nodeName}')
echo "hostport pod $HP_POD on node $HP_NODE"
# hostPort 31180 is published on the node the pod runs on; fetch it from that node.
retry 60 node_http "$HP_NODE" "http://127.0.0.1:31180/hostname"
echo "OK: hostPort reachable on $HP_NODE"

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

echo "ALL ASSERTS PASSED"
