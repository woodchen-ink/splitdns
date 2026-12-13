use super::*;
use apply::confirm;
fn describe(r: &dp::Record) -> String {
    format!("{} {} [{}] → {}", r.name, r.kind, r.line, r.value)
}
fn tagged(c: &cf::Client, id: &str, name: &str) -> Result<Vec<cf::DnsRecord>> {
    Ok(c.records_by_comment(id, "splitdns")?
        .into_iter()
        .filter(|r| same(&r.name, name))
        .collect())
}
fn custom_leftovers(
    c: &cf::Client,
    id: &str,
    ch: &cf::CustomHostname,
) -> Result<Vec<cf::DnsRecord>> {
    let origin = &ch.custom_origin_server;
    if origin.is_empty()
        || c.list_custom_hostnames(id)?
            .iter()
            .any(|o| o.id != ch.id && same(&o.custom_origin_server, origin))
    {
        return Ok(vec![]);
    }
    match c.get_fallback_origin(id) {
        Ok(fo) if !same(&fo.origin, origin) => tagged(c, id, origin),
        _ => Ok(vec![]),
    }
}
pub(super) fn execute(app: &App, h: &Hostname, key: &str, approved: bool) -> Result<String> {
    let z = zone(h);
    match key {
        "teardown.cf_delegation" | "teardown.cf_leftovers" => {
            let (c, id) = parent(app, h)?;
            let delegation = key == "teardown.cf_delegation";
            let rs = if delegation {
                c.list_records(&id, &h.hostname, "NS")?
            } else {
                leftovers(&c, &id, h)?
            };
            if rs.is_empty() {
                return Ok(if delegation {
                    "父区已经没有委派记录了"
                } else {
                    "父区没有本工具留下的记录"
                }
                .into());
            }
            let header = if delegation {
                format!(
                    "将从 {} 删除以下委派记录, 删完 {} 立刻停止解析",
                    h.parent_zone, h.hostname
                )
            } else {
                format!("将从 {} 删除以下由本工具写下的记录", h.parent_zone)
            };
            confirm(approved, header, rs.iter().map(describe_cf).collect())?;
            for r in &rs {
                c.delete_record(&id, &r.id)?;
            }
            Ok(if delegation {
                format!(
                    "已删掉 {} 条委派 NS, {} 不再走 DNSPod。父区其它记录没有任何改动",
                    rs.len(),
                    h.hostname
                )
            } else {
                format!("已从父区删除 {} 条本工具留下的记录", rs.len())
            })
        }
        "teardown.dnspod_records" => {
            let dp = dnspod_client(app, h.dnspod_credential_id)?;
            let rs = match dp.list_records(z) {
                Err(e) if dp::is_domain_not_found(&e) => {
                    return Ok("DNSPod 上已经没有这个域名了, 记录跟着一起没了".into())
                }
                r => r?,
            };
            let (doomed, kept): (Vec<_>, Vec<_>) = rs
                .iter()
                .partition(|r| managed(h, &r.name, &r.line, &r.kind));
            if doomed.is_empty() {
                return Ok(if kept.is_empty() {
                    format!("{z} 下已经没有解析记录了")
                } else {
                    format!(
                        "本工具维护的记录已经清空, {z} 下另有 {} 条别的记录, 原样保留",
                        kept.len()
                    )
                });
            }
            let lines = doomed
                .iter()
                .map(|r| describe(r))
                .chain(
                    kept.iter()
                        .map(|r| describe(r) + "  ← 不是本工具建的, 保留"),
                )
                .collect();
            confirm(
                approved,
                format!(
                    "将从 DNSPod 的 {z} 删除以下 {} 条本工具维护的记录",
                    doomed.len()
                ),
                lines,
            )?;
            for r in &doomed {
                dp.delete_record(z, r.id)?;
            }
            let mut msg = format!("已删掉 {} 条线路 / 验证记录", doomed.len());
            if !kept.is_empty() {
                msg += &format!(", 另外 {} 条不是本工具建的, 原样保留", kept.len())
            }
            Ok(msg)
        }
        "teardown.dnspod_zone" => {
            ensure!(delegated(h), "直托模式不能删除 DNSPod 域名");
            let dp = dnspod_client(app, h.dnspod_credential_id)?;
            if let Err(e) = dp.describe_domain(z) {
                if dp::is_domain_not_found(&e) {
                    return Ok("DNSPod 上已经没有这个域名了".into());
                }
                return Err(e);
            }
            let mut lines: Vec<_> = dp.list_records(z)?.iter().map(describe).collect();
            if lines.is_empty() {
                lines.push("(域名下已经没有解析记录)".into())
            }
            confirm(
                approved,
                format!("将从 DNSPod 删除域名 {z}, 它下面的记录会一起消失"),
                lines,
            )?;
            dp.delete_domain(z)?;
            Ok(format!("已从 DNSPod 删除域名 {z}"))
        }
        "teardown.saas_custom_hostname" => {
            let (c, id) = saas(app, h)?;
            let Some(ch) = c.find_custom_hostname(&id, &h.hostname)? else {
                return Ok("SaaS 区里已经没有这个自定义主机名了".into());
            };
            let doomed = custom_leftovers(&c, &id, &ch)?;
            let mut lines = vec![format!(
                "自定义主机名 {} (主机名状态 {} / 证书状态 {})",
                ch.hostname,
                shown(&ch.status),
                shown(&ch.ssl.status)
            )];
            lines.extend(doomed.iter().map(describe_cf));
            confirm(
                approved,
                format!("将从 {} 删除自定义主机名, 证书会一并吊销", h.saas_zone),
                lines,
            )?;
            c.delete_custom_hostname(&id, &ch.id)?;
            for r in &doomed {
                c.delete_record(&id, &r.id)
                    .with_context(|| format!("自定义主机名已删掉, 但删记录 {} 失败", r.name))?;
            }
            let mut msg = format!("已删掉自定义主机名 {}, 证书一并吊销", h.hostname);
            if !doomed.is_empty() {
                msg += &format!(", 并删掉本工具为它建的 {} 条落点记录", doomed.len())
            }
            Ok(msg)
        }
        "teardown.saas_fallback" => {
            let (c, id) = saas(app, h)?;
            let fo = c.get_fallback_origin(&id)?;
            let name = &h.saas_zone;
            if fo.origin.is_empty() {
                return Ok(format!("{name} 已经没有设置回退源了"));
            }
            let others: Vec<_> = c
                .list_custom_hostnames(&id)?
                .into_iter()
                .map(|v| v.hostname)
                .filter(|n| !same(n, &h.hostname))
                .collect();
            if !others.is_empty() {
                let list = if others.len() > 3 {
                    format!("{} 等 {} 个", others[..3].join(", "), others.len())
                } else {
                    others.join(", ")
                };
                bail!("{name} 里还有 {} 个自定义主机名在用这个回退源 ({list}), 删了它们会全部失效。这一步跳过即可",others.len())
            }
            let doomed = tagged(&c, &id, &fo.origin)?;
            let mut lines = vec![format!("回退源设置 → {}", fo.origin)];
            lines.extend(doomed.iter().map(describe_cf));
            confirm(
                approved,
                format!("将清掉 {name} 的回退源, 该区已经没有别的自定义主机名"),
                lines,
            )?;
            c.delete_fallback_origin(&id)?;
            for r in &doomed {
                c.delete_record(&id, &r.id)
                    .with_context(|| format!("回退源设置已清掉, 但删记录 {} 失败", r.name))?;
            }
            Ok(if doomed.is_empty() {
                format!(
                    "已清掉 {name} 的回退源设置; {} 这条记录不是本工具建的, 没有动",
                    fo.origin
                )
            } else {
                format!(
                    "已清掉 {name} 的回退源设置, 并删掉本工具建的 {} 条记录",
                    doomed.len()
                )
            })
        }
        _ => bail!("拆除步骤 {key} 只能手动完成"),
    }
}
