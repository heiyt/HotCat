//! Keyword search is separate from arbitrary page reads.
use super::*;
const DEFAULT: &str = "https://cn.bing.com/search?format=rss";

pub(super) fn run(endpoint: &str, query: &str) -> R<String> {
    let q = query.trim();
    if q.is_empty()
        || q.chars().count() > 160
        || q.contains("sk-")
        || q.contains("Bearer ")
        || q.chars().any(char::is_control)
    {
        return Err("请提供不含凭据的简短公开关键词".into());
    }
    let builtin = endpoint.trim().is_empty();
    let mut url = url::Url::parse(if builtin { DEFAULT } else { endpoint })?;
    url.query_pairs_mut().append_pair("q", q);
    if !builtin {
        let result = page(url.as_str())?;
        if result.is_empty() {
            return Err("自定义搜索未返回可读结果".into());
        }
        return Ok(result);
    }
    let bytes = download(url.as_str()).map_err(|e| format!("必应搜索暂不可用，{e}"))?;
    parse(std::str::from_utf8(&bytes)?)
}

fn parse(xml: &str) -> R<String> {
    let doc = roxmltree::Document::parse(xml).map_err(|_| "必应没有返回可用的 RSS 结果")?;
    let mut hits = Vec::new();
    for item in doc.descendants().filter(|n| n.has_tag_name("item")) {
        let val = |key: &str| {
            item.children()
                .find(|n| n.has_tag_name(key))
                .and_then(|n| n.text())
                .unwrap_or("")
                .trim()
        };
        let link = val("link");
        if link.len() > 600
            || val("title").is_empty()
            || !url::Url::parse(link).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.host_str().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
            })
        {
            continue;
        }
        hits.push(json!({"title":val("title").chars().take(120).collect::<String>(),"url":link,"summary":val("description").chars().take(320).collect::<String>()}));
        if hits.len() == 6 {
            break;
        }
    }
    if hits.is_empty() {
        return Err("未找到有效搜索结果，请换关键词".into());
    }
    Ok(V::Array(hits).to_string())
}

#[test]
fn rss() {
    let xml="<rss><channel><item><title>测试 &amp; 示例</title><link>https://example.org/</link><description><![CDATA[摘要]]></description></item><item><link>javascript:void()</link><title>X</title></item></channel></rss>";
    let hits: V = serde_json::from_str(&parse(xml).unwrap()).unwrap();
    assert_eq!(hits.as_array().unwrap().len(), 1);
    assert_eq!(hits[0]["title"], "测试 & 示例");
    assert_eq!(hits[0]["summary"], "摘要");
    assert!(parse("<html/>").is_err());
    assert!(run("", "sk-unit-test").is_err());
}
#[test]
fn access() {
    let mut cfg = json!({"web":true,"tools":true,"guest_search":false,"search_url":""});
    let has = |who, voice, cfg: &V| {
        catalog(cfg, who, voice)
            .iter()
            .any(|t| t["function"]["name"] == "search")
    };
    assert!(has(Who::Admin, false, &cfg));
    assert!(has(Who::Owner, true, &cfg));
    assert!(!has(Who::Guest, true, &cfg));
    cfg["guest_search"] = json!(true);
    assert!(has(Who::Guest, true, &cfg));
    assert_eq!(catalog(&cfg, Who::Guest, true).len(), 2);
    cfg["web"] = json!(false);
    assert!(!has(Who::Admin, false, &cfg));
}
