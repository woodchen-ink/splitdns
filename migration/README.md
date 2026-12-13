# Wails → Rust + Tauri 迁移门槛

最终桌面包只依赖 Rust/Tauri 和现有静态前端，不打包 Go 服务、不监听 HTTP 端口。旧代码在切换前是行为对照，不作为新实现的运行时依赖。

## 用旧版生成合成数据

需要 Go 1.25+。将同目录的 `fixture.go.txt` 复制为旧版 checkout 下的 `migration/fixture.go` 后运行。使用一个不存在的临时目标目录，不要传真实数据目录：

```sh
cd server
go run ../migration/fixture.go -out /tmp/splitdns-legacy-fixture
```

输出为旧版生成的 `splitdns.db` 和 `api.json`，包含委派／直托、双栈、内联落点、已绑定账号、密钥不回显以及保留的人工步骤。全部账号、令牌、域名和 IP 都是测试数据。生成过程不调用真实 Cloudflare、DNSPod 或 OAuth API。

## 合并与发布验收

1. Rust 用合成旧库的**副本**启动，无需导入、不重置登录态；接口 JSON、状态码和密钥过滤与旧版一致。验证旧路径、现有库优先及含 WAL 的旧库；测试产物不含真实用户数据。
2. 对委派／直托、配置／拆除、读不到与确实不存在、不可逆操作的预览与确认、双栈及流程进度，用本地 mock 做正反例；不写线上 DNS。
3. 在 Windows 安装版／绿色版以及 macOS Intel／Apple Silicon 上实际启动，验证从旧包升级并读取原数据、OAuth 正常回跳与手动兜底、静态动态路由、签名更新、退出重启和回滚。安装器不得删除数据库。
4. 候选包通过上述验证前，保留旧版发版流程。候选构建与正式发布分开，不从 PR 运行生产签名、上线或发 Release。
