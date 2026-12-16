//! Manual redirects keep every connection behind the same public-address resolver.
use super::{public_ip, R};
use std::{
    io::Read,
    net::ToSocketAddrs,
    time::{Duration, Instant},
};
use url::Url;

pub(super) fn download(url: &str) -> R<Vec<u8>> {
    let agent = ureq::AgentBuilder::new()
        .resolver(|s: &str| Ok(s.to_socket_addrs()?.filter(|a| public_ip(a.ip())).collect()))
        .redirects(0)
        .build();
    let deadline = Instant::now() + Duration::from_secs(12);
    let r = follow(url, |u| {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or("网页读取超时")?;
        match agent.get(u.as_str()).timeout(remaining).call() {
            Ok(response) => Ok(response),
            Err(ureq::Error::Status(code, _)) => Err(format!("网站返回 HTTP {code}").into()),
            Err(_) => Err("连接网页失败，请检查网络、域名或证书".into()),
        }
    })?;
    let mut b = vec![];
    r.into_reader().take(256000).read_to_end(&mut b)?;
    Ok(b)
}

fn follow(url: &str, mut get: impl FnMut(&Url) -> R<ureq::Response>) -> R<ureq::Response> {
    let mut u = Url::parse(url)?;
    let mut seen = Vec::new();
    for _ in 0..=4 {
        u.set_fragment(None);
        if u.scheme() != "https"
            || u.port().is_some()
            || !u.username().is_empty()
            || u.password().is_some()
            || u.domain().is_none()
        {
            return Err("网页及每次跳转都必须使用公开 HTTPS 域名".into());
        }
        if seen.contains(&u) {
            return Err("网页出现循环跳转".into());
        }
        seen.push(u.clone());
        let r = get(&u)?;
        match r.status() {
            200 => return Ok(r),
            301 | 302 | 303 | 307 | 308 => {
                let loc = r
                    .header("Location")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("网站跳转缺少目标地址")?;
                u = u.join(loc)?;
            }
            code => return Err(format!("网站返回 HTTP {code}").into()),
        }
    }
    Err("网页跳转超过 4 次".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn moved(location: &str) -> R<ureq::Response> {
        Ok(format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\n\r\n").parse()?)
    }
    #[test]
    fn relative_then_cross_domain() -> R<()> {
        let r = follow("https://example.org/news/a", |u| match u.as_str() {
            "https://example.org/news/a" => moved("../b"),
            "https://example.org/b" => moved("https://www.example.org/c"),
            "https://www.example.org/c" => Ok(ureq::Response::new(200, "OK", "done")?),
            _ => panic!("unexpected destination"),
        })?;
        assert_eq!(r.into_string()?, "done");
        Ok(())
    }
    #[test]
    fn recheck_each_redirect_and_stop_loops() {
        for loc in [
            "http://example.org",
            "//127.0.0.1/",
            "//[::1]/",
            "//x:y@example.org",
            "//example.org:8443/",
            "#here",
            "",
        ] {
            let mut n = 0;
            assert!(follow("https://example.org", |_| {
                n += 1;
                moved(loc)
            })
            .is_err());
            assert_eq!(n, 1);
        }
        let mut n = 0;
        assert!(follow("https://example.org", |_| {
            n += 1;
            moved(&format!("/{n}"))
        })
        .is_err());
        assert_eq!(n, 5);
    }
}
