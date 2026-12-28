#!/usr/bin/env bash
# Makes the kind cluster rens-test for the ignored tests in crates/core/tests.
# It needs kind, kubectl and Helm 4. All its files are in ~/.cache/rens-test, so your kubeconfig and your Helm repositories do not change.
# To delete the cluster: kind delete cluster --name rens-test --kubeconfig ~/.cache/rens-test/kubeconfig
set -euo pipefail
cd "$(dirname "$0")/.."

folder="$HOME/.cache/rens-test"
mkdir -p "$folder/helm"
export KUBECONFIG="$folder/kubeconfig"
export HELM_REPOSITORY_CONFIG="$folder/helm/repositories.yaml" HELM_REPOSITORY_CACHE="$folder/helm/cache" HELM_CACHE_HOME="$folder/helm/cachehome"

# Kubernetes 1.37 has all the kinds in fixtures.yaml.
kind create cluster --name rens-test --kubeconfig "$KUBECONFIG" --wait 180s \
  --image kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5
kubectl apply -f crates/core/tests/fixtures.yaml

helm repo add metrics-server https://kubernetes-sigs.github.io/metrics-server/
helm repo add prometheus-community https://prometheus-community.github.io/helm-charts
# The kubelet of kind has a certificate that nobody signed.
helm upgrade --install metrics-server metrics-server/metrics-server --namespace kube-system --set 'args={--kubelet-insecure-tls}' --wait --timeout 5m
helm upgrade --install prometheus prometheus-community/prometheus --namespace monitoring --create-namespace --wait --timeout 10m \
  --set alertmanager.enabled=false,prometheus-pushgateway.enabled=false,server.persistentVolume.enabled=false,server.global.scrape_interval=15s
kubectl --namespace demo rollout status deployment/web --timeout 3m

# The first numbers come after a few reads of the metrics.
wait_for() {
  for _ in $(seq 60); do
    if "${@:2}" 2> /dev/null | grep -q "$1"; then return; fi
    sleep 5
  done
  echo "No answer in 5 minutes: ${*:2}" >&2
  exit 1
}
wait_for rens-test-control-plane kubectl top nodes
wait_for '"value"' kubectl get --raw '/api/v1/namespaces/monitoring/services/prometheus-server:80/proxy/api/v1/query?query=rate(node_cpu_seconds_total%5B1m%5D)'
wait_for '"value"' kubectl get --raw '/api/v1/namespaces/monitoring/services/prometheus-server:80/proxy/api/v1/query?query=rate(container_cpu_usage_seconds_total%5B1m%5D)'
wait_for '"value"' kubectl get --raw '/api/v1/namespaces/monitoring/services/prometheus-server:80/proxy/api/v1/query?query=kube_node_status_capacity'
