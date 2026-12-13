# splitdns

在 DNSPod 上做分线路解析、并配合 Cloudflare for SaaS 让其中一条线路继续走 CF CDN (含优选)
—— 这套流程的配置、执行与巡检工具。接入方式有两种: 把子域名从 Cloudflare 委派到 DNSPod (委派模式),
或根域名本来就托管在 DNSPod (直托模式)。只有桌面版一种形态。

## 端目录

- `rust-core/` — 原生 Rust 业务库：`/api`、巡检、平台客户端、SQLite。没有独立进程或网络监听。
- `web/` — 原有 Next.js 静态导出前端。
- `src-tauri/` — Rust/Tauri 桌面壳；用同源应用协议直接分派静态资源和 Rust API。
- `packaging/` — 桌面打包资源。保留已有发布名、签名清单协议、macOS Bundle ID 与 Windows 安装位置。

## 兼容性约束

- SQLite 仍在原路径，保留原表、列、索引、主键、布尔零值、时间戳含义及备份格式。不要重建正常的旧库。
- 不监听端口，不引入 Cookie 或 CSRF 机制；本机账号绑定仍是 API 门禁，未登录请求由原有白名单规则处理。
- 不要把任意远程页面导航到应用内 WebView，也不要允许远程来源调用应用协议。
- 旧 Wails/Go 实现在迁移前的 Git 历史中，兼容性验证入口见 `migration/README.md`。

## 数据模型

- `account` — 当前登录的 CZL Connect 账号, 单行表 (主键恒为 1)。
  令牌字段不序列化, 前端只拿得到昵称头像那些资料
- `credential` — 平台 API 凭据 (Cloudflare / 腾讯云 DNSPod)。密钥字段 `skip_serializing`, 只写不读;
  **不要改成 `#[serde(skip)]`** —— 那是双向的, 会把请求体里的密钥一起丢掉
- `origin` — 回源目标。一个回源可被多个访问域名共用, 改一处全部跟着变。
  `address` 是落点主机名背后的源站 IP, 只在程序要替你建那条橙云记录时才用得上;
  双栈用逗号 / 空白分隔填多个 (IPv4 建 A、IPv6 建 AAAA), 解析用 `dns::split_values`。
  `saas_custom` 的 `sni` 留空时补成落点值 (`catalog::fill_sni`, 回源库与内联落点两条写入路径都过一遍):
  CF 默认拿源服务器名握手, 留空虽然也能回源, 却会让"源站要给这个名字挂 router"从流程里消失
- `hostname` — 访问域名, 记录它在 CF 父区 / CF SaaS 区 / DNSPod 三处的落点。
  **`parent_zone` 为空即直托模式**, 判定统一走 `Hostname::delegated()`; 直托时 `cf_credential_id` 恒为 0,
  SaaS 区凭据保存时必定填进 `saas_credential_id` (没有父区凭据可回落), `dnspod_domain` 按凭据可见的
  域名列表推导 (最长后缀, `discover::fill_hostname`)。
  空 `parentZone` 在保存请求里有歧义 (委派 = 待推导, 直托 = 就该为空), 所以模式由请求专属字段
  `directDnspod` 显式声明, 不落库
- `route` — `访问域名 × 线路 → 落点` 的绑定。落点二选一: 引用 `origin`, 或直接内联填值 (`origin_id` 为 0),
  判定统一走 `Route::target()`。IP 落点可以双栈: `value` 逗号分隔填一个 IPv4 + 一个 IPv6, 同一线路建 A + AAAA
  (`records::expected`); 多值只许是 IP 且每族至多一个, 保存时校验 (`catalog::validate`)
- `plan` / `step` — 流程实例与步骤。持久化是因为流程中多步要等 DNS 生效, 天然跨会话。
  `plan.kind` 分 `setup` (配置到位) 与 `teardown` (把痕迹撤掉), 同一域名两条流程可以并存;
  这一列之前的数据是空串, 一律按 `setup` 解释 (`plan::create` 与列表页进度都照此处理)

`origin.kind` 与 `step.key` 都是开放式取值: 消费侧按模式识别 + 兜底处理, 新增取值不需要前端同步发版。

**DNS 名与落点值的比较只用 `rust-core/src/dns.rs` 那一份** (归一、区归属、相对名、记录类型、地址比较):
发现、保存校验、巡检与写入各写一份就会漂移成"检查说对、动手时又认为不对"。

**表结构在 `rust-core/src/schema.sql`**, 取自旧版建出来的库; 只做加列加表, 测试会逐字比对新建库与旧库的结构。

## 核心行为

- **登录** (`rust-core/src/account/` + `src-tauri/src/main.rs`): CZL Connect 的
  Authorization Code + PKCE, Public Client 没有 `client_secret` (桌面程序里的密钥用户都挖得出来)。
  **强制登录**: 没绑账号时 `/api` 全线 401 (豁免 `/api/auth/`、`/api/healthz`、`/api/open`),
  前端 `AuthGate` 同步只渲染登录页。两层都要有 —— 只拦前端, 开个 devtools 就能拿未登录状态去改生产 DNS;
  只拦后端, 界面会变成一片报错。
  授权页走**系统浏览器**而不是自家 webview: 要复用浏览器里已有的 CZL Connect 登录态,
  而且第三方登录页放进 webview, 用户没有地址栏可以核对域名
- **一次授权没有结论之前, 登录状态不能显示成"既没在等待也没出错"** (`rust-core/src/account/tests.rs` 守着这条):
  收到回调不等于结束, 后面还有换令牌与拉用户信息两次网络请求, 这段时间 `Waiting` 必须继续为真
  (`flow::Pending.exchanging`), 收尾时清流程与记错误也必须在同一把锁里做完。
  露出那一瞬间前端就会停掉轮询, 之后回调成功也没人来看一眼 —— 现象是日志写着"授权回调处理完成"、
  界面却一直停在登录页, 再点一次登录反而"好了" (那次请求顺手重拉了登录态)。
  **收尾只能由真正接手过这次流程的那一路来做**: 浏览器那个停住的标签页刷新一下就会把回调再发一次,
  拿过期回调去清正跑着的流程等于把用户刚发起的登录判死
- **令牌刷新** (`rust-core/src/account/token.rs`): 剩余有效期不足 5 分钟就先刷, 由 `Account.token` 那把锁串行化 ——
  并发拿同一个 `refresh_token` 换两次, 服务端一旦轮换就把自己刷废了。
  **只有 `invalid_grant` 才清本地登录态**: 网络不通 / 5xx 只是这次没刷上, 当成"要重新登录"会让人断个网就被自己的
  工具锁在门外; 那类失败进冷却期 (`RETRY_GAP`), 否则前端轮询会把它变成对授权服务器的连打。
  服务端不轮换时不回 `refresh_token`, **拿空值覆盖等于自己清了登录态**, 要保留旧值
- **接入模式** (`Hostname::delegated()`): 两种模式共用同一套步骤 / 巡检 / 拆除机制, 差别只在
  "父区相关的东西存不存在" —— 直托模式不生成 `cf.*` 步骤、不巡检父区、不报委派问题,
  DCV TXT 与线路记录照旧写进 DNSPod。线路记录的主机记录名统一走 `records::route_name`
  (访问域名相对 DNSPod 域名): 委派模式与直托根域名都是 `@`, 直托子域名是相对名, 不要再硬编码 `@`。
  直托模式的 NS 指向只在 DNSPod 自己报 `DNS_ERROR` 时提醒 (warn 级 `dnspod.ns_unpointed`) ——
  它的检测有滞后, 空值不能当"已确认正常"
- **优选就是一条指向优选域名的线路**: 类型用 `cname` (优选 IP 用 `ip`), 不要建成 `saas_fallback` ——
  「设置回退源」那一步会拿 `saas_fallback` 落点去设整个区的回退源, 优选域名不在本区, 设上去会把回源打断
  (`engine::fallback` 已加"默认线优先"的防御, 但建模就别踩)。流量经优选域名进 CF 边缘后按 Host 头
  找自定义主机名, 所以优选线照样依赖 SaaS 区那套配置
- **巡检** (`rust-core/src/engine/{inspect,check}.rs`): 一次拉齐三个平台的实际状态, 再按规则判定。
  任何一处拉取失败都转成 Finding, 不让整个报告消失; 同时记进 `Snapshot.fetch_errors`,
  **判定层必须区分"确实没有"和"根本没读到"** —— 两者在快照里长得一模一样, 混淆会让拆除流程谎报清干净了。
  回退源是整个区共享的: 值对账 (`saas.fallback_mismatch`) 只在该域名自己声明了「SaaS 回退源」落点时做
  (期望值三处同口径, 都走 `engine::fallback`), 只挂自定义源服务器的域名不对它下结论 ——
  区里实际的回退源可能归同区别的域名管, 显示旧值不一定是错
- **流程** (`rust-core/src/engine/`): 步骤分 `manual` / `auto` / `wait`。
  能自动做的直接调 API, 做完仍然走一次巡检验证 —— 平台接口返回 200 不等于配置已经生效。
  **同一域名同一类型只留一条流程, 进页面时复用并把步骤对齐当前配置** (`plan::create`: 缺的补、
  不适用的删、模板信息覆盖、状态与时间戳保留)。**不能只复用 `running` 的** —— 走完最后一步流程就变 `done`,
  再按 `running` 找必然落空而重建一条, 手动确认过的步骤全部回到未开始; 能自动验证的会被下一轮巡检立刻翻回完成,
  于是看起来只有"程序验不了的那一步"在反复退回
- **列表页的进度** (`rust-core/src/catalog.rs`): `GET /api/hostnames` 每个域名带上各条流程的完成度,
  数据全来自本地库的步骤状态 (`done + skipped` 算走完), **列表页一个平台接口都不调** —— 逐个域名巡检慢且吃配额,
  实际状态进详情页按需巡检。同一类型有多条流程时只留一条: 优先在跑的, 否则取最新的
- **账号自动匹配** (`rust-core/src/discover.rs`): `/api/discover/cf-zones` 返回 `zone + 归属凭据`, 不带 `credentialId`
  就聚合全部 CF 账号; `/api/discover/parent-zone` 同样带出凭据。存域名时 `cfCredentialId` 可以留空, 由访问域名反查填上 ——
  域名落在哪个账号下是客观事实, 不该让人先选账号再选区。SaaS 区落在别的账号时才写 `saasCredentialId`
- **回源落点解析** (`rust-core/src/discover.rs`): 落点是主机名时, CF 里必须有一条指向源站的橙云记录, 流量才转得出去。
  回源是多个域名共用的公共资料、身上没有凭据与 zone, 所以按"哪份 CF 凭据看得见管辖这个名字的 zone"反查
  (最长后缀匹配, 判据同 `derive_parent`)。**读不到 zone 列表时必须报"无法判定"而不是"不归我们管"** ——
  后者会让整条检查静默消失。建记录只补缺失, 已存在的一律不覆盖: 那是线上正在生效的解析。
  **同名多条记录是正常的** (A + AAAA 双栈), 只有同一类型重复才算说不清; 登记的源站 IP 只跟同类型的那条比。
  回退源那条橙云记录走的是同一个 `ensure_origin_record`
- **拆除流程** (`rust-core/src/engine/teardown.rs`, `step.key` 前缀 `teardown.`): 按 撤委派 → 清 DNSPod 记录 →
  删 DNSPod 域名 → 删自定义主机名 → 清回退源 → 清父区验证记录 的顺序逐步撤。
  **第一步必须是撤委派**: 反过来先删 DNSPod 域名, 委派还指着不再托管它的 NS, 解析器拿到 SERVFAIL 且会一直重试。
  直托模式没有撤委派 / 删域名 / 清父区三步, 清线路记录就是停止解析的那一刀;
  **"删 DNSPod 域名"在直托模式连生成都不生成** —— 那是用户根域名的整个 DNS, 跳过都嫌给了机会。
  **认领判据** (`records::managed`): 本工具维护的 = 声明过线路的落点记录 + 两条确切名字的验证 TXT
  (`_acme-challenge.*` / `_cf-custom-hostname.*` 相对名精确匹配), 不按"位置 + 类型"泛认 ——
  直托模式的区里全是用户自己的解析, 泛认会把别人的记录送进待删清单。
  删自定义主机名时一并清掉本工具为它建的落点记录, 但区里还有别的自定义主机名指着同一个源服务器、
  或它本身就是回退源时不动 —— 少删一条只是残留, 多删一条是别人的线上流量。
  删本地记录不在流程里 (删完流程自己也没了), 走 `DELETE /api/hostnames/{id}`
- **线路记录对账** (`rust-core/src/engine/records.rs` 的线路对账, 巡检与写入共用): 按 `线路 × 记录类型` 一一对应,
  缺的新增、值不符的覆盖、类型对不上的已有记录优先改成缺的那条 (CNAME → A 不留空窗), 剩下的删
  (如去掉 IPv6 后残留的 AAAA)。同线路同类型多条判为说不清, 拒绝执行而不是猜。
  换类型 / 删记录的线路顺序是 删 → 改 → 建 —— CNAME 与 A / AAAA 同名同线路不能共存, 先建会被 DNSPod 拒。
  IP 比较走 `dns::same_target` (IPv6 写法不唯一), 不要用 `dns::same`
- **不可逆操作**: 清理父区被遮蔽的记录、覆盖 / 删除与配置不符的线路记录 (改回源后旧记录就走这条路换成新落点),
  以及全部拆除步骤。未带 `confirm` 时只返回待动清单并报 `apply::Confirmation` (业务码 4090), 清单必须逐条列出来,
  只报"有 N 条"等于让人闭眼点确认。线路补缺失不用确认 (老线路补 IPv6 就是这条), 换类型的线路连新增一起等确认;
  动手按实时记录定位 (快照没有记录 ID, 同拆除)
- **跳过**: `step.status = skipped` 是终态, 不再验证也不阻塞流程收尾。给拆除用 ——
  想留着 DNSPod 域名、回退源还有别人在用, 都是合理的"这步不做"
- **验证退回**: 曾经通过的步骤在巡检发现线上被改动后会退回 `waiting`, 不会一直显示完成。
  **步骤验证的覆盖面必须等于这一步会写的全部字段** (「设置回退源」的值不只状态、「添加自定义主机名」
  连源服务器一起看): 少看一个字段, 漂移后步骤停在完成态, 而前端只给未完成的步骤渲染执行按钮 ——
  巡检报着错、修复入口却不存在, 用户被卡死
- **数据搬家** (`rust-core/src/backup.rs`): 导出走 `VACUUM INTO` 取一致性快照; 导入前校验文件头与必备表,
  替换前另存带时间戳的备份, 写入失败自动回滚。
  **导出副本里的 `account` 表会被清掉** (`backup::snapshot`): 备份是业务数据不是身份, 那份 `refresh_token`
  拿到手就能以本人身份调 CZL Connect。平台密钥保留 (换机器就是要它们), 登录换台机器重登一次。
  同理导入别人的库之后本机会变成未登录 —— 必备表里不含 `account`, 老备份照样导得进来
- **自动更新** (`rust-core/src/updater/` + `src-tauri/src/update/`): 读公开仓库的
  GitHub `releases/latest`, 启动 10 秒后查一次、之后每 6 小时一次 (未认证限流 60 次/小时, 前端只读内存状态不触发检查)。
  **每个包都要过签名**: CI 用 `tools/release-sign` 给全部产物出 `SHA256SUMS` + ed25519 签名
  (私钥在 secret `UPDATE_SIGNING_KEY`, 公钥是 `src-tauri/updatekey.pub` 编进二进制), 客户端先验清单签名再比对安装包摘要,
  顺序不能反。公钥为空、版本号不是 `vX.Y.Z` (本地构建为 `dev`, CI 用编译期环境变量 `SPLITDNS_VERSION` 注入) 时整个功能关闭。
  安装手段由桌面壳给出: exe 在安装根目录下 = 安装版, 静默跑新安装器 `/S /relaunch` 后退出 (安装器等 exe 释放再覆盖、装完拉起新版本 ——
  Windows 允许给运行中的 exe 改名, 改名成功不代表老进程退了, 要用"能否以写方式打开"来等);
  否则是绿色版, 把运行中的 exe 改名 `.old` 腾位置写入新 exe, 带 `--wait-pid` 拉起新进程 ——
  **新进程必须等老进程退干净**, 不然单实例锁还在老进程手里, 新进程会把自己当第二个实例转交参数后退出。
  macOS 用 zip 里钉过票据的 .app 原地替换: 解到 .app 同级的 `.splitdns-update-*` (同卷 rename), `codesign --verify` 过了再换,
  `open -n` 带 `--wait-pid` 拉起新版本 (不带 `-n` 只会激活老窗口), 临时目录由新版本启动时清掉。
  App Translocation / 在 DMG 里运行 / 目录不可写时启动就判定为 `manual_reason`, 安装只解压并在访达里选中新版本,
  状态落 `manual` (`Outcome::Manual`) 而不是报错; 解在更新下载目录而不是「下载」, 后者要过隐私授权弹窗。
  `/api/update` 不要求登录: 登录流程出 bug 时, 修复它的版本得能在登录页装上

## 平台上踩过的坑 (改动相关代码前先看这里)

- **CF for SaaS 的自定义源服务器不是解析目标**: 解析指向 SaaS 区里任意一条橙云记录即可, 边缘按 Host 头找自定义主机名
- **但自定义源服务器自己必须是本账号 DNS 里的一条橙云记录** (CF 明文要求, 不能填 IP): 没建或者是灰云,
  回源就直接失败, 而自定义主机名页面上主机名状态、证书状态照样显示有效, 从那边一点异常都看不出来
- **`custom_origin_sni` 是企业版字段** (错误码 1456): 与源服务器同名时根本不用发, CF 默认就拿它当 SNI
- **DNSPod 免费版 TTL 最低 600**, 更小的值接口直接拒; 线路只有 默认 / 境内 / 境外
- **DNSPod 新加的域名默认暂停**, 不启用解析则记录全对也不生效; 状态判定用黑名单 (只有 PAUSE/SPAM 算停),
  白名单只认 `ENABLE` 会把 `LOCK` 和小写误判
- **腾讯云同一语义的错误码挂在不同前缀下** (`InvalidParameter.` / `FailedOperation.`), 按后缀匹配;
  "域名不存在"因此收敛成 `dnspod::is_domain_not_found`, 不要把它和网络 / 权限错误混在一起判
- **CF for SaaS 的回退源是整个区共享的**: 区里还有别的自定义主机名时删掉它, 那些主机名会一起失效。
  拆除前必须先数一遍 (`list_custom_hostnames`, 必须翻到最后一页), 有别人就拒绝执行而不是让用户确认一下就删
- **本工具写进 CF 的记录都带 `splitdns` 开头的备注**: 拆除时靠 `comment.startswith` 认回自己的痕迹,
  名字和类型都不稳定, 只有备注是。新增写记录的地方备注也必须以 `splitdns` 开头
- **WebView2 里 multipart 上传的文件部分是空的**: 上传走裸请求体, 别用 `FormData`
- **CZL Connect 只支持 PKCE 的 `S256`**, `plain` 发过去会被拒
- **授权回跳走 `splitdns://callback` 自定义协议**, 落点是桌面壳而不是某个 HTTP 接口。
  正常通路是 Tauri 的单实例转发: 系统拉起第二个进程, 把回调地址转交给已经开着的那个 ——
  **PKCE 的 `verifier` 只在发起授权那个进程的内存里**, 转交不到就换不出令牌 (冷启动收到回调必然如此,
  提示用户重新发起即可, 不要为此把 verifier 落库)。
  协议注册有三处: NSIS 装机时 (`packaging/windows/splitdns.nsi`)、macOS 的 `CFBundleURLTypes` (`src-tauri/Info.plist`)、
  以及每次启动时写 HKCU (Windows 桌面壳启动注册) —— 最后这处是给绿色版和"换过目录"准备的。
  三处写的描述都得是 Windows 惯例的 `URL:splitdns Protocol`, 且**只能用 ASCII**:
  它会被塞进 NSIS 脚本, makensis 不按 UTF-8 读的话中文就成乱码。
- **任何一处协议都可能不通** (安全软件拦、Linux 没有发行形态): 登录页始终留着"手动粘贴回调地址"那条路
  (`POST /api/auth/callback`), 别把它当成调试功能删掉

## 前端要点

- **主机名一律用 `components/host-picker.tsx` 输入**: 打前缀 + 选 CF 域名后缀, 后缀选不到时才退回手打整串。
  `manual` 状态由调用方持有, 不能靠"当前值匹不匹配得上"反推 —— 那样用户刚清空前缀就会被弹回选择模式

- 这版 shadcn 底层是 **Base UI 不是 Radix**: `Select.Value` 默认渲染 value 本身, 要传函数才显示选项文字;
  `Button` 没有 `asChild`, 用 `buttonVariants()` 给 `Link` 加 class
- **静态导出的动态路由不能用 `useParams`**: 真实 ID 由 Tauri 应用协议映射到 `_` 占位符模板, 那份模板构建期的参数字面量就是 `_`;
  要从 `usePathname()` 解析, 且等挂载后再判定
- **`AuthGate` 包住导航与全部页面**: 未登录时整页只有登录界面, 不给一排点不动的入口。
  等待授权回跳期间才开轮询 (`waiting` 为真时 1s 一次) —— 授权在应用外面完成, 前端没有任何回调可接;
  平时一次都不多问。任何接口返回 401 都在 `providers.tsx` 的 cache `onError` 里统一失效登录态,
  不要在各个调用点各判一次
- **退出登录不能 `qc.clear()`**: 它连登录态那条查询一起从缓存里摘掉, 挂在上面的闸门就再也等不到下一次结果,
  界面卡在业务页的一片 401 上。要清就用 `predicate` 挑掉 `auth` 之外的那些, 再把登录态就地写成未登录
- **轮询的判据是"还没登录", 不是"正在等回跳"**: 后者要求后端的流程状态一刻不差地跟着变, 中间但凡有一瞬间
  显示成没在等待, 轮询就停了, 界面从此不会再更新。登录成功后完全停掉, 未登录时这个请求只读本地一行

## 命令

```bash
cd web && npm ci && npm run build && npx eslint app components lib && cd ..
cargo test --locked --manifest-path rust-core/Cargo.toml
cargo test --locked --no-default-features --manifest-path src-tauri/Cargo.toml
cargo run --locked --manifest-path src-tauri/Cargo.toml
```

**桌面窗口没有独立标题栏**: 应用顶栏就是标题栏 (`data-tauri-drag-region`), Windows 自绘窗口按钮
(`components/window-controls.tsx`, 根布局挂一次), macOS 保留系统红黄绿按钮。行高与两侧占位只用 `globals.css` 的
`--titlebar-*` 三个变量, 新增占满窗口顶边的页面 (如登录页) 也要用; 右上角浮层从顶栏下方开始。
WebView 能调的命令只有 `src-tauri/capabilities/main.json` 里那几条窗口操作, 业务一律走 `/api`。

日志是 JSON 行, 在安装根目录 `logs/splitdns.log`; 授权回调、令牌刷新、步骤执行、导入与更新都有记录, 不写密钥与令牌。
WebView2 数据目录是 `cache/webview`, 不要改回旧版用过的 `cache/webview2`。
工具链版本锁在 `rust-toolchain.toml`; `cargo fmt --check` 与 `cargo clippy -- -D warnings` 在 CI 里是硬门槛。

发布守则：旧版的 Windows 单文件绿色版、固定路径安装器（支持 `/S /relaunch`）、macOS 通用包与
Ed25519 签名清单必须兼容。候选测试需要实际覆盖旧版升级、OAuth 回跳、签名更新与回滚，参见
`migration/README.md`。WebView2 由 Windows 安装器按需安装。生产构建只在审核后使用签名密钥。
