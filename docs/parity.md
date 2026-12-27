# Соответствие Freelens 2.2.0

Список получен из исходников тега `v2.2.0`. Статусы: `[x]` готово и проверено на экране или живым тестом, `[~]` готово, но проверено не полностью. Для панелей: живой тест строит панель каждого вида из реального объекта, но экран просмотрен не у всех, `[ ]` не сделано, `[-]` исключено.

## Исключено по решению пользователя

- [-] Расширения: страница Extensions, загрузчик, API, настройки расширений
- [-] Marketplace: страница, индекс, реестр установки
- [-] Команды `Extensions: Installed`, `Extensions: Marketplace`, пункт меню `Extensions`
- [-] Сборки для Linux и Windows (отложены), настройки образа node shell для Windows остаются

## Списки ресурсов

- [x] Horizontal Pod Autoscalers (`configuration_hpa`): Name, Namespace, Metrics, Min Pods, Max Pods, Replicas, Age, Conditions
- [x] Leases (`configuration_leases`): Name, Namespace, Holder, Age
- [x] Limit Ranges (`configuration_limitranges`): Name, Namespace, Age
- [x] Config Maps (`configuration_configmaps`): Name, Namespace, Keys, Age
- [x] Mutating Admission Policies (`config_mutating_admission_policies`): Name, Mutations, Age
- [x] Mutating Admission Policy Bindings (`config_mutating_admission_policy_bindings`): Name, Policy, Age
- [x] Mutating Webhook Configs (`config_mutating_webhook_configurations`): Name, Webhooks, Age
- [x] Pod Disruption Budgets (`configuration_distribution_budgets`): Name, Namespace, Min Available, Max Unavailable, Current Healthy, Desired Healthy, Age
- [x] Priority Classes (`configuration_priority_classes`): Name, Value, Global Default, Age
- [x] Resource Quotas (`configuration_quotas`): Name, Namespace, Age
- [x] Runtime Classes (`configuration_runtime_classes`): Name, Handler, Age
- [x] Secrets (`configuration_secrets`): Name, Namespace, Keys, Type, Age
- [x] Validating Admission Policies (`config_validating_admission_policies`): Name, Validations, Age
- [x] Validating Admission Policy Bindings (`config_validating_admission_policy_bindings`): Name, Policy, Actions, Age
- [x] Validating Webhook Configs (`config_validating_webhook_configurations`): Name, Webhooks, Age
- [~] Vertical Pod Autoscalers (`configuration_vpa`): Name, Namespace, Mode, Age, Conditions. В kind нет этого CRD
- [x] Custom Resources (`crd`): Resource, Group, Version, Short Names, Scope, Age
- [x] view.tsx (`custom`): Name, Namespace, Age
- [x] Events (`events`): Type, Reason, Message, Namespace, Involved Object, Source, Count, Last Seen
- [x] Namespaces (`namespaces`): Name, Labels, Age, Status
- [x] Endpoint Slices (`network_endpoint_slices`): Name, Namespace, Address Type, Ports, Endpoints, Age
- [x] Endpoints (`network_endpoints`): Name, Namespace, Endpoints, Age
- [x] Ingress Classes (`network_ingress_classess`): Name, Controller, API Group, Scope, Kind, Age
- [x] Ingresses (`network_ingresses`): Name, Namespace, Class, LoadBalancers, Rules, Age
- [x] Network Policies (`network_policies`): Name, Namespace, Policy Types, Age
- [x] Services (`network_services`): Name, Namespace, Type, Cluster IP, External IP, Ports, Age, Status
- [x] Nodes (`nodes`): Name, CPU, Memory, Disk, Pods, Instance Type, Node Group, Capacity, Roles, Taints, Version, Kernel Version, Internal IP, Age, Schedulable, Conditions.
- [~] Pod Security Policies (`access_pod_security_policies`): Name, Privileged, Volumes, Age. В новых версиях Kubernetes этого вида нет
- [x] Storage Classes (`storage_classes`): Name, Provisioner, Reclaim Policy, Default, Age
- [x] Volume Attachments (`storage_volume_attachments`): Name, Attacher, Node, Persistent Volume, Attached, Age
- [x] Persistent Volume Claims (`storage_volume_claims`): Name, Namespace, Storage class, Size, Pods, Age, Status
- [x] Persistent Volumes (`storage_volumes`): Name, Storage Class, Capacity, Claim, Age, Status
- [x] Certificate Signing Requests (`access_certificate_signing_requests`): Name, Signer, Requestor, Requested Duration, State, Age
- [x] Cluster Role Bindings (`access_cluster_role_bindings`): Name, Cluster Role, Types, Bindings, Age
- [x] Cluster Roles (`access_cluster_roles`): Name, Age
- [x] Role Bindings (`access_role_bindings`): Name, Namespace, Role, Types, Bindings, Age
- [x] Roles (`access_roles`): Name, Namespace, Age
- [x] Service Accounts (`access_service_accounts`): Name, Namespace, Age
- [x] Cron Jobs (`workload_cronjobs`): Name, Namespace, Schedule, Timezone, Resumed, Active, Last schedule, Age
- [x] Daemon Sets (`workload_daemonsets`): Name, Namespace, Desired, Current, Ready, Updated, Available, Node Selector, Age
- [x] Deployments (`workload_deployments`): Name, Namespace, Replicas, Ready, Desired, Updated, Available, Age, Conditions
- [x] Jobs (`workload_jobs`): Name, Namespace, Resumed, Status, Succeeded, Completions, Parallelism, Duration, Age
- [x] Pods (`workloads_pods`): Name, (warning), Namespace, Containers, CPU, Memory, Restarts, Controlled By, Node, IP, Ports, QoS, Age, Status, (logs).
- [x] Replica Sets (`workload_replicasets`): Name, Namespace, Desired, Current, Ready, Age
- [x] Replication Controllers (`workload_replication_controllers`): Name, Namespace, Desired, Current, Ready, Selector
- [x] Stateful Sets (`workload_statefulsets`): Name, Namespace, Ready, Desired, Age

Отличия:

- Freelens меняет местами колонки Desired и Current у Replication Controllers. Здесь порядок верный.

## Панель подробностей

- [x] certificate-signing-request-details
- [~] config-map-details
- [x] cronjob-details
- [~] daemonset-details
- [x] deployment-details
- [~] details
- [x] details-images
- [x] details-resources
- [~] endpoint-details
- [~] endpoint-slice-details
- [~] event-details
- [-] extension-details
- [x] helm-chart-details
- [~] ingress-class-details
- [~] ingress-details
- [~] job-details
- [x] kube-event-details
- [x] kube-object-details
- [x] kubernetes-cluster-details.injectable
- [~] lease-details
- [~] limit-range-details
- [~] mutating-admission-policies-details
- [~] mutating-admission-policy-bindings-details
- [~] mutating-webhook-configurations-details
- [~] namespace-details
- [~] network-policy-details
- [x] pod-details
- [~] pod-details-affinities
- [x] pod-details-container
- [x] pod-details-containers
- [~] pod-details-ephemeral-containers
- [~] pod-details-init-containers
- [x] pod-details-list
- [~] pod-details-resources
- [~] pod-details-secrets
- [~] pod-details-statuses
- [x] pod-details-tolerations
- [~] pod-details-topology-spread-constraints
- [~] pod-disruption-budgets-details
- [~] pod-security-policy-details
- [-] port-forward-details. Щелчок по строке открывает объект, потому что в панели Freelens те же поля, что в строке
- [~] priority-classes-details
- [x] release-details
- [x] release-details-content
- [x] release-details-drawer
- [x] release-details-drawer-toolbar
- [x] release-details-model.injectable
- [~] replicaset-details
- [~] replication-controller-details
- [~] resource-quota-details
- [~] runtime-classes-details
- [~] runtime-classes-details-tolerations
- [x] secret-details
- [~] service-details
- [~] service-details-endpoint-slices
- [~] statefulset-details
- [x] storage-class-details
- [~] validating-admission-policies-details
- [~] validating-admission-policy-bindings-details
- [~] validating-webhook-configurations-details
- [~] volume-attachment-details
- [x] volume-claim-details
- [~] volume-details
- [x] volume-details-list
- [~] vpa-details
- [x] weblink-details.injectable

Отличия:

- `MemoryPressure`, `DiskPressure`, `PIDPressure` и `NetworkUnavailable` со статусом `False` имеют нейтральный бейдж. Freelens красит их как ошибку.
- Secret не показывает Last Applied Configuration, потому что там могут быть открытые значения.
- Значения ConfigMap в переменных окружения читаются один раз, когда открывается панель.
- Replication Controller масштабируется из меню в том же окне, что и Deployment. В Freelens ползунок стоит в самой панели.
- `resourceFieldRef` учитывает делитель так же, как kubelet.

## Действия над объектами

Все действия проверены через интерфейс на кластере kind.

- [x] Edit
- [x] Delete, force delete, снятие finalizers. Отличие: k8r передаёт UID, поэтому новый объект с тем же именем остаётся
- [x] Массовое удаление
- [x] Pod: Shell, Attach, Logs, Debug
- [x] Workload: Logs, Scale, Restart
- [-] Deployment: Rollback. В Freelens 2.2.0 этого действия нет, есть только откат релиза Helm (M4)
- [x] ReplicaSet, ReplicationController: Scale
- [x] Job: Logs, Suspend, Resume
- [x] CronJob: Trigger, Suspend, Resume
- [x] Node: Shell, Cordon, Uncordon, Drain, Stop draining. Остановка проверена с поддельным kubectl: его процесс завершается
- [x] ServiceAccount: Kubeconfig. Нужен секрет с токеном, как в Freelens. `current-context` указывает на существующий контекст, в Freelens нет
- [x] IngressClass: Set as default
- [x] Service/Pod port: Start, Stop, Open port-forward. Открытие браузера не проверено
- [x] Secret: показ и правка значений
- [~] Кнопка «+» над списком создаёт Namespace, Secret, ResourceQuota, ServiceAccount, Role, ClusterRole, RoleBinding, ClusterRoleBinding. На экране созданы Namespace, Secret, ResourceQuota и RoleBinding, живым тестом ServiceAccount и RoleBinding
- [x] RoleBinding, ClusterRoleBinding: добавление и удаление субъектов
- [x] ConfigMap: правка значений. Значения больше 50 000 байт и двоичные только для чтения

## Dock

- [x] Terminal (kubectl shell кластера)
- [~] Logs: контейнер, timestamps, previous, follow, поиск, скачивание, несколько pod. Запись файла проверена тестом, системный диалог нет
- [x] Create resource с шаблонами. Отличие: k8r сначала выполняет `kubectl create`. Для объектов, которые уже есть, он спрашивает и затем выполняет `kubectl apply`
- [x] Edit resource: managed fields, sort keys, Save / Save & Close. Отличие: если те же места в кластере изменил кто-то другой, k8r не сохраняет. Он предлагает сравнить версии, перенести свои правки или отказаться от них. Списки Kubernetes он объединяет по их ключам: контейнеры, тома и переменные по `name`, `volumeMounts` по `mountPath`, порты по номеру и протоколу. Остальные списки он берёт из текста пользователя целиком. Места, где правка пользователя заменяет чужую, он называет
- [x] Install chart
- [x] Upgrade chart
- [~] Полный экран, сворачивание, изменение высоты и закрытие вкладок. Сворачивание на экране не проверено

Отличия:

- Терминал не передаёт мышь программам и не поддерживает ввод через IME.
- Shell в контейнерах Windows не поддерживается.
- Лог выделяется целыми строками.
- Возобновлённый Job показывает «Running». В Freelens он остаётся «Suspended».
- Логи workload читаются не более чем из 20 подов. Это число меняется в настройках, как в Freelens.

## Палитра команд

- [x] Catalog: Open
- [x] Preferences: Open
- [x] Clusters: Search ...
- [x] Cluster: Open terminal
- [x] Terminal: Open
- [x] Hotbar: Switch ...
- [x] Hotbar: Add Hotbar ...
- [x] Hotbar: Remove Hotbar ...
- [x] Hotbar: Rename Hotbar ...
- [x] Переход к любому пункту сайдбара

## Меню приложения

- [x] Edit
- [x] Add Cluster
- [x] Close Window
- [x] File
- [x] Help
- [x] Welcome
- [-] Documentation. У k8r нет своего сайта
- [x] Licenses
- [-] Support. У k8r нет своего сайта
- [-] What's new. У k8r нет страницы выпусков
- [x] Quit
- [x] Back
- [x] Forward
- [x] Catalog
- [x] Command Palette...
- [x] Reload. Загружает заново страницу кластера, а не всё окно
- [x] View
- [x] Actual Size
- [x] Zoom In
- [x] Zoom Out

Сочетания клавиш те же, что в Freelens. Нажатия в самом системном меню на экране не проверены.

## Настройки приложения

- [x] Auto-Hide Hotbar
- [x] Menu-bar Settings
- [x] Sidebar menu order
- [~] Start-up. Файл входа пишется и удаляется в тесте. Вход в систему не проверен
- [x] Locale Timezone
- [~] Font family. Внутри k8r только RobotoMono, остальные берутся из системы. Короткое имя тоже подходит: `Liberation` находит Liberation Mono, `FiraCode` находит FiraCode Nerd Font. Неизвестное имя даёт RobotoMono
- [x] Font size
- [~] Line numbers. Только On и Off: Relative и Interval в редакторе GPUI Kit нет
- [~] Minimap. Нет: в редакторе GPUI Kit её нет
- [x] Tab size
- [x] Pods in a combined logs tab
- [x] Path to helm binary
- [x] Server-side apply
- [x] Synced Items
- [x] Kubectl binary download. Freelens поставляет kubectl и helm вместе с приложением. k8r берёт их из PATH, а если helm там нет, загружает его. Контрольные суммы те же
- [x] Directory for binaries
- [x] Download mirror
- [x] Custom mirror URL
- [x] Path to kubectl binary
- [x] Accent color
- [x] Overview style
- [x] Variant
- [x] Theme
- [x] Files not applied
- [x] Zoom
- [~] Certificate Trust. Не проверено с чужим сертификатом
- [~] HTTP Proxy. Терминал получает переменную. Загрузка через живой прокси не проверена
- [~] Terminal copy & paste. Мышью не проверено
- [x] Terminal Shell Path
- [x] Terminal theme
- [x] Kubeconfig syncs
- [~] Themes: выбор, импорт, экспорт. Системные диалоги файлов на экране не проверены

## Настройки кластера

- [x] Accessible Namespaces
- [x] Path to kubectl binary
- [x] Path to helm binary
- [x] Label
- [~] Icon Color. Картинка: PNG, JPEG, GIF или WebP до 1 МБ, SVG нет. Системный диалог на экране не проверен
- [x] Accent Color
- [x] Kubeconfig
- [x] Working Directory
- [x] Default Namespace
- [x] Hide metrics from the UI
- [x] Cluster Name
- [x] Performance
- [x] Node shell image for Linux
- [~] Node shell image for Windows. Не проверено на узле с Windows
- [x] Image pull secret
- [x] Debug container image
- [x] Prometheus
- [x] Prometheus service address
- [x] Prometheus HTTPS requests
- [x] Custom path prefix
- [~] Prometheus ingress/route. Не проверено на OpenShift
- [~] Bearer token. Не проверено на OpenShift
- [x] Prometheus request method
- [x] Filesystem mountpoints
- [~] HTTP Proxy. Живым тестом проверен `proxy-url` из kubeconfig, поле формы не проверено

## Каркас

- [~] Каталог: категории, поиск, сортировка, меню сущности, подробности, добавление в хотбар. Скрывать колонки нельзя. Версия и дистрибутив видны только у подключённого кластера
- [x] Weblinks
- [~] Добавление кластера из текста и файлов. Системный диалог выбора файлов на экране не проверен
- [x] Синхронизация kubeconfig
- [x] Хотбары: создание, переименование, удаление, перетаскивание, автоскрытие
- [x] Welcome. Открывается из меню Help
- [x] Избранное и Favorites Overview
- [x] Поиск по сайдбару и порядок пунктов
- [x] Фильтр namespace
- [x] Права и новые CRD перечитываются каждые 15 минут. Freelens показывает новый CRD сразу
- [x] История вперёд/назад
- [~] Уведомления
- [x] Обзор кластера
- [x] Обзор workloads
- [x] Port Forwarding
- [x] Helm: Charts, Releases, репозитории
- [x] Автономный терминал. Открывается кнопкой справа в верхней панели
- [x] Трей. Пункты меню вызваны из кода, мышью не нажаты. Без окна кластеры отключаются, и пробросы портов останавливаются
- [x] Импорт данных Freelens
- [x] Обрыв связи (в Freelens такой полосы нет): нижняя полоса становится оранжевой и показывает время обрыва, ошибку, время до следующей попытки и кнопку `Try now`. Строки остаются на экране, списки, логи и пробросы портов продолжаются сами
- [~] Сон компьютера: k8r сразу соединяется заново. Проверено с подставным сигналом о сне, настоящий сон не проверялся. Терминалы в подах после обрыва сами не восстанавливаются

## Метрики и обзоры

Проверено на кластере kind с Prometheus (чарт `prometheus-community/prometheus` 31.3.1) и metrics-server. Переключатель Control plane / Worker проверен с временным поддельным узлом.

Не проверено:

- Настоящие установки Lens, OpenShift, Stacklight, Prometheus Operator и Google Managed Prometheus. Проверено только то, что Prometheus принимает все их запросы.
- Числа на графиках PersistentVolumeClaim и Ingress: в тестовом кластере их нет, панель показывает «Metrics not available at the moment».
- Предупреждение «Specified limits are higher than node capacity!» и значок предупреждения о версии kubelet на экране. Правило для версий kubelet проверяет unit-тест.

Отличия:

- Линии графиков прямые. Freelens рисует сглаженные кривые.
- Ширина и сортировка колонок в таблицах обзоров не сохраняются, меню колонок в них нет.
- Прямой URL и токен Prometheus действуют только для провайдера OpenShift. Freelens применяет их и после выбора другого провайдера, хотя поля уже скрыты.
- Кластер, которого нет на экране, не запрашивает метрики. Проверено по счётчику запросов API-сервера: 0 запросов в Prometheus за 110 с.

## Helm

Проверено на кластере kind с Helm 4.3.0 и отдельным списком репозиториев: установка, обновление, изменение values, откат, удаление одного и нескольких релизов, добавление и удаление репозитория.

Не проверено:

- Helm 3. Для него k8r не передаёт аргументы server-side apply, но на настоящем Helm 3 это не запускалось.
- Репозиторий со своим CA и с сертификатом клиента. Репозиторий с паролем проверен: пароль не виден в списке процессов и в тексте ошибки.
- Выбор файла ключа и сертификата в системном диалоге.

Отличия:

- Репозитории открываются кнопкой Repositories на странице Charts. В настройках они появятся в M5.
- Релизы приходят через watch, поэтому список обновляется сам. Freelens опрашивает Helm.
- Если закрыть вкладку во время установки, Helm закончит работу, а результат придёт уведомлением.
- Иконка чарта в формате SVG заменяется иконкой Helm, как в Freelens.
- В README не показываются вложенные ссылки вида `[[текст](адрес)](адрес)`.
