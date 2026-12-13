//! Bounded local cues, applied only after visibility and identity checks.
use super::Inbox;
use std::collections::HashSet;

impl Inbox {
    pub(super) async fn association_labels(&self) -> Result<Vec<(String, String)>, sqlx::Error> {
        sqlx::query_as("SELECT l.name,lower(a.alias) FROM memory_label_aliases a JOIN memory_labels l ON l.id=a.label_id
                WHERE l.enabled AND length(a.alias)>=2 AND length(l.name)<=48 ORDER BY a.alias LIMIT 512")
                .fetch_all(&self.0).await
    }
}

const CONCEPTS: &[&[&str]] = &[
    &[
        "入睡",
        "睡着",
        "睡觉",
        "睡了",
        "睡下",
        "晚安",
        "点睡",
        "久睡",
        "熬夜",
        "bedtime",
        "fell asleep",
    ],
    &["起床", "睡醒", "醒了", "点醒", "woke up"],
    &["画图", "画画", "绘画", "插画", "画稿", "那张图", "生图"],
    &["作业", "功课", "习题", "homework"],
    &["上班", "下班", "加班", "打卡", "公司里"],
    &["考试", "备考", "考完", "考得", "考场"],
    &["那首歌", "歌曲", "音乐", "听歌", "歌单"],
    &["那本书", "小说", "读书", "阅读"],
];

pub(super) struct Cue<'a> {
    exact: HashSet<String>,
    topics: Vec<Vec<&'a str>>,
    referring: bool,
}
impl<'a> Cue<'a> {
    pub(super) fn new(text: &str, labels: &'a [(String, String)]) -> Self {
        let text = text.chars().take(512).collect::<String>().to_lowercase();
        let referring = [
            "之前",
            "记得",
            "上次",
            "昨晚",
            "昨天",
            "那天",
            "前天",
            "刚刚",
            "刚才",
            "那首",
            "那本",
            "那张",
            "那个",
            "上回",
            "后来",
            "提过",
            "说过",
            "还在",
            "接着",
            "怎么样了",
            "last time",
            "yesterday",
            "remember",
        ]
        .iter()
        .any(|s| text.contains(s));
        let mut topics: Vec<Vec<&str>> = CONCEPTS
            .iter()
            .filter(|group| group.iter().any(|t| text.contains(t)))
            .map(|g| g.to_vec())
            .collect();
        let mut matched = HashSet::new();
        for (name, alias) in labels {
            if (text.contains(alias) || text.contains(&name.to_lowercase())) && matched.insert(name)
            {
                let aliases: Vec<_> = labels
                    .iter()
                    .filter(|(n, _)| n == name)
                    .map(|(_, s)| s.as_str())
                    .collect();
                // A built-in synonym and its configured label count as one signal.
                if let Some(old) = topics
                    .iter_mut()
                    .find(|g| g.iter().any(|s| aliases.contains(s)))
                {
                    old.extend(aliases);
                } else {
                    topics.push(aliases)
                }
            }
        }
        Self {
            exact: keywords(&text),
            topics,
            referring,
        }
    }
    pub(super) fn score(&self, other: &str) -> usize {
        let exact = self.exact.intersection(&keywords(other)).count().min(8);
        let lower = other.chars().take(512).collect::<String>().to_lowercase();
        let topics = self
            .topics
            .iter()
            .filter(|g| g.iter().any(|s| lower.contains(s)))
            .count();
        if exact == 0 && !self.referring && topics < 2 {
            return 0;
        }
        exact * 4 + topics * 2
    }
    pub(super) fn specific(&self) -> bool {
        !self.topics.is_empty()
    }
}

fn keywords(text: &str) -> std::collections::HashSet<String> {
    let chars: Vec<_> = text.to_lowercase().chars().take(320).collect();
    chars
        .windows(4)
        .filter(|w| w.iter().all(|c| c.is_alphanumeric()))
        .map(|w| w.iter().collect::<String>())
        .filter(|s| {
            !matches!(
                s.as_str(),
                "what"
                    | "that"
                    | "this"
                    | "were"
                    | "with"
                    | "have"
                    | "here"
                    | "your"
                    | "ould"
                    | "them"
                    | "when"
                    | "then"
                    | "你觉得呢"
                    | "我不知道"
                    | "我觉得我"
                    | "你怎么看"
                    | "可以吗我"
                    | "怎么回事"
                    | "我想问一"
                    | "想问一下"
                    | "我想知道"
                    | "你知道吗"
                    | "你还记得"
                    | "还记得吗"
                    | "你还记不"
                    | "还记不记"
                    | "记不记得"
                    | "我想问你"
                    | "你在干嘛"
                    | "怎么样了"
                    | "我们刚才"
                    | "我之前说"
                    | "你还好吗"
                    | "你今天在"
                    | "你昨天在"
                    | "刚才那个"
                    | "刚才说的"
            )
        })
        .collect()
}

impl Inbox {
    pub(in crate::inbox) async fn recent_activity_terms(
        &self,
        since: i64,
        now: i64,
    ) -> Result<HashSet<String>, sqlx::Error> {
        let messages:Vec<String>=sqlx::query_scalar("WITH sample AS MATERIALIZED (
           SELECT seq FROM events WHERE received_ms BETWEEN ? AND ? ORDER BY received_ms DESC LIMIT 96)
           SELECT e.payload -> '$.content' FROM sample s CROSS JOIN shareable_recent_observations e ON e.seq=s.seq
           WHERE e.payload -> '$.content' IS NOT NULL LIMIT 32")
           .bind(since).bind(now).fetch_all(&self.0).await?;
        if messages.len() < 2 {
            return Ok(HashSet::new());
        }
        let labels = self.association_labels().await?;
        let mut counts = std::collections::HashMap::new();
        for raw in messages {
            let Some(text) = serde_json::from_str(&raw)
                .ok()
                .and_then(|v| super::evidence_text(&v))
            else {
                continue;
            };
            let sample = text.chars().take(192).collect::<String>().to_lowercase();
            let hits = labels
                .iter()
                .filter(|(_, a)| sample.contains(a))
                .map(|(l, _)| l)
                .collect::<HashSet<_>>();
            for label in hits {
                *counts.entry(label).or_insert(0) += 1;
            }
        }
        Ok(labels
            .iter()
            .filter(|(l, _)| counts.get(l).is_some_and(|n| *n >= 2))
            .map(|(_, a)| a.clone())
            .collect())
    }
}
