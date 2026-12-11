CLUSTER   ?= dev
NAMESPACE ?= farm
RELEASE   ?= renderfarm
CHART     ?= ./chart
VALUES    ?= chart/values-dev.yaml

# Newest numeric (timestamp) tag of the worker image in local Docker.
# Override with: make up TAG=1796925003
LATEST := $(shell docker images --format '{{.Tag}}' renderfarm/worker | grep -E '^[0-9]+$$' | sort -rn | head -1)
TAG    ?= $(if $(LATEST),$(LATEST),dev)
IMAGES  = renderfarm/browser:$(TAG) renderfarm/stream:$(TAG) renderfarm/worker:$(TAG)

.DEFAULT_GOAL := help
.PHONY: help tag context load up restart status logs-stream logs-worker open pause down clean nuke

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-14s\033[0m %s\n", $$1, $$2}'

tag: ## Show which image tag will be deployed
	@echo $(TAG)

context: ## Point kubectl at the kind cluster
	kubectl config use-context kind-$(CLUSTER)

load: ## Load the images for $(TAG) into the kind nodes
	kind load docker-image $(IMAGES) --name $(CLUSTER)

up: context load ## Load images and install/upgrade the platform
	helm upgrade --install $(RELEASE) $(CHART) \
		--namespace $(NAMESPACE) --create-namespace \
		-f $(VALUES) \
		--set imageTag=$(TAG)
	@echo "Deployed tag $(TAG). Watch it come up with: make status"

restart: ## Restart app deployments (for when the same tag was rebuilt)
	kubectl rollout restart deployment/browser deployment/stream deployment/worker -n $(NAMESPACE)

status: ## Show release and pod status
	helm list -n $(NAMESPACE)
	kubectl get pods -n $(NAMESPACE)

logs-stream: ## Tail stream logs (all pods)
	kubectl logs -n $(NAMESPACE) -l app=stream -f --tail=50 --prefix

logs-worker: ## Tail worker logs (all pods)
	kubectl logs -n $(NAMESPACE) -l app=worker -f --tail=50 --prefix

open: ## Print the URL
	@echo "http://farm.localhost"

pause: ## Scale everything to zero (keeps release and data)
	kubectl scale deployment browser stream worker --replicas=0 -n $(NAMESPACE)
	kubectl scale statefulset redis rustfs --replicas=0 -n $(NAMESPACE)

down: ## Uninstall the release (PVCs and data are kept)
	helm uninstall $(RELEASE) -n $(NAMESPACE)

clean: down ## Uninstall and delete PVCs (loses redis and rustfs data)
	kubectl delete pvc --all -n $(NAMESPACE)

nuke: ## Delete the whole namespace (shared cluster: make sure it's yours)
	kubectl delete namespace $(NAMESPACE)
