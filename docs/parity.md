# Соответствие Freelens 2.2.0

Список получен из исходников тега `v2.2.0`. Статусы: `[x]` готово и проверено, `[ ]` не сделано, `[-]` исключено.

## Исключено по решению пользователя

- [-] Расширения: страница Extensions, загрузчик, API, настройки расширений
- [-] Marketplace: страница, индекс, реестр установки
- [-] Команды `Extensions: Installed`, `Extensions: Marketplace`, пункт меню `Extensions`
- [-] Сборки для Linux и Windows (отложены), настройки образа node shell для Windows остаются

## Списки ресурсов

- [ ] Horizontal Pod Autoscalers (`configuration_hpa`): Name, Namespace, Metrics, Min Pods, Max Pods, Replicas, Age, Conditions
- [ ] Leases (`configuration_leases`): Name, Namespace, Holder, Age
- [ ] Limit Ranges (`configuration_limitranges`): Name, Namespace, Age
- [ ] Config Maps (`configuration_configmaps`): Name, Namespace, Keys, Age
- [ ] Mutating Admission Policies (`config_mutating_admission_policies`): Name, Mutations, Age
- [ ] Mutating Admission Policy Bindings (`config_mutating_admission_policy_bindings`): Name, Policy, Age
- [ ] Mutating Webhook Configs (`config_mutating_webhook_configurations`): Name, Webhooks, Age
- [ ] Pod Disruption Budgets (`configuration_distribution_budgets`): Name, Namespace, Min Available, Max Unavailable, Current Healthy, Desired Healthy, Age
- [ ] Priority Classes (`configuration_priority_classes`): Name, Value, Global Default, Age
- [ ] Resource Quotas (`configuration_quotas`): Name, Namespace, Age
- [ ] Runtime Classes (`configuration_runtime_classes`): Name, Handler, Age
- [ ] Secrets (`configuration_secrets`): Name, Namespace, Keys, Type, Age
- [ ] Validating Admission Policies (`config_validating_admission_policies`): Name, Validations, Age
- [ ] Validating Admission Policy Bindings (`config_validating_admission_policy_bindings`): Name, Policy, Actions, Age
- [ ] Validating Webhook Configs (`config_validating_webhook_configurations`): Name, Webhooks, Age
- [ ] Vertical Pod Autoscalers (`configuration_vpa`): Name, Namespace, Mode, Age, Conditions
- [ ] Custom Resources (`crd`): Resource, Group, Version, Short Names, Scope, Age
- [ ] view.tsx (`custom`): Name, Namespace, Age
- [ ] Events (`events`): Type, Reason, Message, Namespace, Involved Object, Source, Count, Last Seen
- [ ] Namespaces (`namespaces`): Name, Labels, Age, Status
- [ ] Endpoint Slices (`network_endpoint_slices`): Name, Namespace, Address Type, Ports, Endpoints, Age
- [ ] Endpoints (`network_endpoints`): Name, Namespace, Endpoints, Age
- [ ] Ingress Classes (`network_ingress_classess`): Name, Controller, API Group, Scope, Kind, Age
- [ ] Ingresses (`network_ingresses`): Name, Namespace, Class, LoadBalancers, Rules, Age
- [ ] Network Policies (`network_policies`): Name, Namespace, Policy Types, Age
- [ ] Services (`network_services`): Name, Namespace, Type, Cluster IP, External IP, Ports, Age, Status
- [ ] Nodes (`nodes`): Name, CPU, Memory, Disk, Pods, Instance Type, Node Group, Capacity, Roles, Taints, Version, Kernel Version, Internal IP, Age, Schedulable, Conditions
- [ ] Pod Security Policies (`access_pod_security_policies`): Name, Privileged, Volumes, Age
- [ ] Storage Classes (`storage_classes`): Name, Provisioner, Reclaim Policy, Default, Age
- [ ] Volume Attachments (`storage_volume_attachments`): Name, Attacher, Node, Persistent Volume, Attached, Age
- [ ] Persistent Volume Claims (`storage_volume_claims`): Name, Namespace, Storage class, Size, Pods, Age, Status
- [ ] Persistent Volumes (`storage_volumes`): Name, Storage Class, Capacity, Claim, Age, Status
- [ ] Certificate Signing Requests (`access_certificate_signing_requests`): Name, Signer, Requestor, Requested Duration, State, Age
- [ ] Cluster Role Bindings (`access_cluster_role_bindings`): Name, Cluster Role, Types, Bindings, Age
- [ ] Cluster Roles (`access_cluster_roles`): Name, Age
- [ ] Role Bindings (`access_role_bindings`): Name, Namespace, Role, Types, Bindings, Age
- [ ] Roles (`access_roles`): Name, Namespace, Age
- [ ] Service Accounts (`access_service_accounts`): Name, Namespace, Age
- [ ] Cron Jobs (`workload_cronjobs`): Name, Namespace, Schedule, Timezone, Resumed, Active, Last schedule, Age
- [ ] Daemon Sets (`workload_daemonsets`): Name, Namespace, Desired, Current, Ready, Updated, Available, Node Selector, Age
- [ ] Deployments (`workload_deployments`): Name, Namespace, Replicas, Ready, Desired, Updated, Available, Age, Conditions
- [ ] Jobs (`workload_jobs`): Name, Namespace, Resumed, Status, Succeeded, Completions, Parallelism, Duration, Age
- [ ] Pods (`workloads_pods`): Name, (warning), Namespace, Containers, CPU, Memory, Restarts, Controlled By, Node, IP, Ports, QoS, Age, Status, (logs)
- [ ] Replica Sets (`workload_replicasets`): Name, Namespace, Desired, Current, Ready, Age
- [ ] Replication Controllers (`workload_replication_controllers`): Name, Namespace, Desired, Current, Ready, Selector
- [ ] Stateful Sets (`workload_statefulsets`): Name, Namespace, Ready, Desired, Age

## Панель подробностей

- [ ] certificate-signing-request-details
- [ ] config-map-details
- [ ] cronjob-details
- [ ] daemonset-details
- [ ] deployment-details
- [ ] details
- [ ] details-images
- [ ] details-resources
- [ ] endpoint-details
- [ ] endpoint-slice-details
- [ ] event-details
- [ ] extension-details
- [ ] helm-chart-details
- [ ] ingress-class-details
- [ ] ingress-details
- [ ] job-details
- [ ] kube-event-details
- [ ] kube-object-details
- [ ] kubernetes-cluster-details.injectable
- [ ] lease-details
- [ ] limit-range-details
- [ ] mutating-admission-policies-details
- [ ] mutating-admission-policy-bindings-details
- [ ] mutating-webhook-configurations-details
- [ ] namespace-details
- [ ] network-policy-details
- [ ] pod-details
- [ ] pod-details-affinities
- [ ] pod-details-container
- [ ] pod-details-containers
- [ ] pod-details-ephemeral-containers
- [ ] pod-details-init-containers
- [ ] pod-details-list
- [ ] pod-details-resources
- [ ] pod-details-secrets
- [ ] pod-details-statuses
- [ ] pod-details-tolerations
- [ ] pod-details-topology-spread-constraints
- [ ] pod-disruption-budgets-details
- [ ] pod-security-policy-details
- [ ] port-forward-details
- [ ] priority-classes-details
- [ ] release-details
- [ ] release-details-content
- [ ] release-details-drawer
- [ ] release-details-drawer-toolbar
- [ ] release-details-model.injectable
- [ ] replicaset-details
- [ ] replication-controller-details
- [ ] resource-quota-details
- [ ] runtime-classes-details
- [ ] runtime-classes-details-tolerations
- [ ] secret-details
- [ ] service-details
- [ ] service-details-endpoint-slices
- [ ] statefulset-details
- [ ] storage-class-details
- [ ] validating-admission-policies-details
- [ ] validating-admission-policy-bindings-details
- [ ] validating-webhook-configurations-details
- [ ] volume-attachment-details
- [ ] volume-claim-details
- [ ] volume-details
- [ ] volume-details-list
- [ ] vpa-details
- [ ] weblink-details.injectable

## Действия над объектами

- [ ] Edit
- [ ] Delete (и force delete, finalizers)
- [ ] Массовое удаление
- [ ] Pod: Shell, Attach, Logs, Debug
- [ ] Workload: Logs, Scale, Restart
- [ ] Deployment: Rollback
- [ ] ReplicaSet: Scale
- [ ] Job: Suspend/Resume
- [ ] CronJob: Trigger, Suspend, Resume
- [ ] Node: Shell, Cordon, Uncordon, Drain, Stop draining
- [ ] ServiceAccount: Kubeconfig
- [ ] StorageClass: Set as default
- [ ] Service/Pod port: Start, Stop, Open port-forward
- [ ] Secret: показ и правка значений
- [ ] ConfigMap: правка значений

## Dock

- [ ] Terminal (kubectl shell кластера)
- [ ] Logs: контейнер, timestamps, previous, follow, поиск, скачивание, несколько pod
- [ ] Create resource с шаблонами
- [ ] Edit resource: managed fields, sort keys, Save / Save & Close
- [ ] Install chart
- [ ] Upgrade chart
- [ ] Полный экран, сворачивание, переименование и закрытие вкладок

## Палитра команд

- [ ] Catalog: Open
- [ ] Preferences: Open
- [ ] Clusters: Search ...
- [ ] Cluster: Open terminal
- [ ] Terminal: Open
- [ ] Hotbar: Switch ...
- [ ] Hotbar: Add Hotbar ...
- [ ] Hotbar: Remove Hotbar ...
- [ ] Hotbar: Rename Hotbar ...
- [ ] Переход к любому пункту сайдбара

## Меню приложения

- [ ] Edit
- [ ] Add Cluster
- [ ] Close Window
- [ ] File
- [ ] Help
- [ ] Welcome
- [ ] Documentation
- [ ] Licenses
- [ ] Support
- [ ] What's new
- [ ] Quit
- [ ] Back
- [ ] Forward
- [ ] Catalog
- [ ] Command Palette...
- [ ] Reload
- [ ] View
- [ ] Actual Size
- [ ] Zoom In
- [ ] Zoom Out

## Настройки приложения

- [ ] Auto-Hide Hotbar
- [ ] Menu-bar Settings
- [ ] Sidebar menu order
- [ ] Start-up
- [ ] Locale Timezone
- [ ] Font family
- [ ] Font size
- [ ] Line numbers
- [ ] Minimap
- [ ] Tab size
- [ ] Pods in a combined logs tab
- [ ] Path to helm binary
- [ ] Server-side apply
- [ ] Synced Items
- [ ] Kubectl binary download
- [ ] Directory for binaries
- [ ] Download mirror
- [ ] Custom mirror URL
- [ ] Path to kubectl binary
- [ ] Accent color
- [ ] Overview style
- [ ] Variant
- [ ] Theme
- [ ] Files not applied
- [ ] Zoom
- [ ] Certificate Trust
- [ ] HTTP Proxy
- [ ] Terminal copy & paste
- [ ] Terminal Shell Path
- [ ] Terminal theme
- [ ] Kubeconfig syncs
- [ ] Themes: выбор, импорт, экспорт

## Настройки кластера

- [ ] Accessible Namespaces
- [ ] Path to kubectl binary
- [ ] Path to helm binary
- [ ] Label
- [ ] Icon Color
- [ ] Accent Color
- [ ] Kubeconfig
- [ ] Working Directory
- [ ] Default Namespace
- [ ] Hide metrics from the UI
- [ ] Cluster Name
- [ ] Performance
- [ ] Node shell image for Linux
- [ ] Node shell image for Windows
- [ ] Image pull secret
- [ ] Debug container image
- [ ] Prometheus
- [ ] Prometheus service address
- [ ] Prometheus HTTPS requests
- [ ] Custom path prefix
- [ ] Prometheus ingress/route
- [ ] Bearer token
- [ ] Prometheus request method
- [ ] Filesystem mountpoints
- [ ] HTTP Proxy

## Каркас

- [ ] Каталог: категории, поиск, меню сущности, добавление в хотбар
- [ ] Weblinks
- [ ] Добавление кластера из текста и файлов
- [ ] Синхронизация kubeconfig
- [ ] Хотбары: создание, переименование, удаление, перетаскивание, автоскрытие
- [ ] Welcome
- [ ] Избранное и Favorites Overview
- [ ] Поиск по сайдбару и порядок пунктов
- [ ] Фильтр namespace
- [ ] История вперёд/назад
- [ ] Уведомления
- [ ] Обзор кластера
- [ ] Обзор workloads
- [ ] Port Forwarding
- [ ] Helm: Charts, Releases
- [ ] Автономный терминал
- [ ] Трей
- [ ] Импорт данных Freelens
