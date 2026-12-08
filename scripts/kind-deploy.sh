#!/usr/bin/env bash
# Build the images, load them into the kind nodes, and (re)deploy the chart.
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER=renderfarm
# A fresh tag per deploy. With a fixed tag like "dev", Kubernetes can't tell the image changed.
TAG=${TAG:-$(date +%s)}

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
helm upgrade --install renderfarm ./chart \
  --namespace renderfarm --create-namespace \
  --set-string imageTag="$TAG" \
  --wait --timeout 5m

kubectl get pods -o wide
