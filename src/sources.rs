//! Web activity belongs to this turn only. Never trust model-generated citations.
use super::*;

#[derive(Default, serde::Serialize)]
pub struct Sources {
    searches: usize,
    pages: usize,
    failures: usize,
    links: Vec<V>,
}
impl Sources {
    pub fn has_search(&self) -> bool {
        self.searches > 0
    }
    pub fn attempted(&self) -> bool {
        self.searches + self.pages + self.failures > 0
    }
    pub fn record(&mut self, name: &str, args: &V, result: &R<String>) {
        if !matches!(name, "search" | "read_page") {
            return;
        }
        let Ok(s) = result else {
            self.failures += 1;
            return;
        };
        if name == "search" {
            self.searches += 1;
            if let Ok(hits) = serde_json::from_str::<Vec<V>>(s) {
                for hit in hits {
                    self.add(field(&hit, "url"), field(&hit, "title"), false);
                }
            }
        } else {
            self.pages += 1;
            self.add(field(args, "url"), "", true);
        }
    }
    fn add(&mut self, link: &str, title: &str, read: bool) {
        let Ok(url) = url::Url::parse(link) else {
            return;
        };
        let Some(host) = url.domain() else { return };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || link.len() > 1024
        {
            return;
        }
        if let Some(old) = self.links.iter_mut().find(|x| x["url"] == link) {
            if read {
                old["read"] = json!(true);
            }
        } else if self.links.len() < 10 {
            let title = if title.is_empty() { host } else { title };
            self.links.push(
                json!({"title":title.chars().take(120).collect::<String>(),"url":link,"read":read}),
            );
        }
    }
    pub fn guidance(&self) -> &'static str {
        if self.pages > 0 {
            "有网页正文可用。仅用工具返回的内容作依据，区分摘要和正文。"
        } else if self.has_search() {
            "已得到搜索结果，尚未读到网页正文。可据相关摘要回答并注明据搜索摘要，不得声称读过原文。原文打开失败不等于搜索失败。"
        } else {
            "本轮联网工具未取得资料。明确告知未核实，禁止声称查到资料或编造来源。"
        }
    }
}

#[test]
fn summary_survives_page_failure() {
    let mut s = Sources::default();
    let hits = json!([{"url":"https://example.org/a","title":"测试"},{"url":"javascript:void(0)","title":"假链接"}]);
    s.record("search", &V::Null, &Ok(hits.to_string()));
    s.record("read_page", &V::Null, &Err("检查页".into()));
    assert!(s.has_search() && s.guidance().contains("摘要"));
    assert_eq!((s.links.len(), s.pages, s.failures), (1, 0, 1));
    s.record(
        "read_page",
        &json!({"url":"https://example.org/a"}),
        &Ok("原文".into()),
    );
    assert_eq!(s.links.len(), 1);
    assert_eq!(s.links[0]["read"], true);
}
