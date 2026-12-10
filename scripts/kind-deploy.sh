#!/usr/bin/env bash
# Build the images, load them into the kind nodes, and (re)deploy the chart.
#
# Defaults match the shared dev cluster (kind cluster "dev", context kind-dev).
# Override for a throwaway cluster: CLUSTER=renderfarm NAMESPACE=renderfarm ./scripts/kind-deploy.sh
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER=${CLUSTER:-dev}
NAMESPACE=${NAMESPACE:-farm}
RELEASE=${RELEASE:-renderfarm}
VALUES=${VALUES:-chart/values-dev.yaml}
# A fresh tag per deploy. With a fixed tag like "dev", Kubernetes can't tell the image changed.
TAG=${TAG:-$(date +%s)}

if ! kind get clusters | grep -qx "$CLUSTER"; then
  echo "kind cluster '$CLUSTER' not found. Available: $(kind get clusters | tr '\n' ' ')" >&2
  exit 1
fi

load() {
  kind load docker-image "$1" --name "$CLUSTER" || {
    echo "docker-image load failed; trying an archive instead"
    f="/tmp/$(echo "$1" | tr '/:' '__').tar"
    docker save "$1" -o "$f"
    kind load image-archive "$f" --name "$CLUSTER"
  }
}

for svc in worker stream browser; do
  docker build -t "renderfarm/$svc:$TAG" "./$svc"
  load "renderfarm/$svc:$TAG"
done

# --set-string matters: a numeric tag passed with plain --set can render as 1.7e+09.
helm upgrade --install "$RELEASE" ./chart \
  --namespace "$NAMESPACE" --create-namespace \
  -f "$VALUES" \
  --set-string imageTag="$TAG" \
  --wait --timeout 5m

kubectl -n "$NAMESPACE" get pods -o wide
