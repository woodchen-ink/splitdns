//! DNS 名与落点值的统一口径。发现、保存校验、巡检与写入必须用同一份判定:
//! 任何一处各写一份, 就会出现"检查说对、动手时又认为不对"的漂移。
use std::net::IpAddr;

/// 大小写不敏感; CF 与 DNSPod 对结尾点的处理不一致, 比较前先归一。
pub(crate) fn normalize(s: &str) -> String {
    let s = s.trim();
    s.strip_suffix('.').unwrap_or(s).to_lowercase()
}

pub(crate) fn same(a: &str, b: &str) -> bool {
    normalize(a) == normalize(b)
}

/// 主机名是否归某个区管辖, 区顶点本身也算。
pub(crate) fn in_zone(host: &str, zone: &str) -> bool {
    let (h, z) = (normalize(host), normalize(zone));
    !z.is_empty() && (h == z || h.ends_with(&format!(".{z}")))
}

/// 相对某个区的主机记录写法, 区顶点是 `@`; 不属于该区时原样返回。
pub(crate) fn relative(name: &str, zone: &str) -> String {
    let (n, z) = (normalize(name), normalize(zone));
    if n == z {
        "@".into()
    } else {
        n.strip_suffix(&format!(".{z}")).unwrap_or(&n).into()
    }
}

/// 双栈落点用逗号 / 空白分隔填多个地址。
pub(crate) fn split_values(raw: &str) -> Vec<&str> {
    raw.split([',', '，', ';', ' ', '\t', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// IPv4 映射的 IPv6 仍按 AAAA 处理。
pub(crate) fn record_type(value: &str) -> &'static str {
    match value.trim().parse::<IpAddr>() {
        Ok(IpAddr::V4(_)) => "A",
        Ok(IpAddr::V6(_)) => "AAAA",
        Err(_) => "CNAME",
    }
}

/// IPv6 写法不唯一, 两边都是 IP 时按地址比, 否则按主机名比。
pub(crate) fn same_target(a: &str, b: &str) -> bool {
    match (a.trim().parse::<IpAddr>(), b.trim().parse::<IpAddr>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => same(a, b),
    }
}
