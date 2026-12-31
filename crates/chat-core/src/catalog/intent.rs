//! Local ranking only. Never grants access, executes a call or sends text off-device.
//! Combine object and verb cues so that word order and intervening words don't matter.
pub(crate) fn rank(text: &str) -> Vec<&'static str> {
    let has = |terms: &[&str]| terms.iter().any(|word| text.contains(word));
    let file = has(&[
        "文件",
        "目录",
        "工作区",
        "笔记",
        "文档",
        "日志",
        "workspace",
        "file",
        "folder",
        ".txt",
        ".md",
        ".log",
        ".csv",
    ]);
    let find = has(&[
        "找", "查", "搜", "在哪", "含有", "包含", "find", "search", "locate",
    ]);
    let open = has(&[
        "读", "打开", "看", "总结", "概括", "讲", "内容", "read", "open", "summar", "review",
    ]);
    let web = has(&["网页", "链接", "网址", "网站", "url", "link", "web page"]);
    let url = text.contains("https://")
        || text
            .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-'))
            .any(|s| {
                s.rsplit_once('.').is_some_and(|(host, tld)| {
                    !host.is_empty()
                        && matches!(
                            tld,
                            "com"
                                | "org"
                                | "net"
                                | "cn"
                                | "io"
                                | "dev"
                                | "ai"
                                | "rs"
                                | "me"
                                | "edu"
                                | "gov"
                                | "app"
                                | "co"
                                | "info"
                                | "xyz"
                                | "gg"
                                | "moe"
                        )
                })
            });
    let open = open || has(&["访问", "官网", "主页", "逛", "browse", "visit"]);
    let current = has(&["最新", "今天", "现在", "实时", "recent", "latest", "today"]);
    let info = has(&[
        "新闻", "天气", "价格", "版本", "发布", "news", "weather", "price", "release",
    ]);
    let own = has(&["你", "you"])
        && has(&[
            "刚",
            "今天",
            "昨天",
            "昨晚",
            "最近",
            "这会",
            "today",
            "yesterday",
            "recently",
        ])
        && has(&[
            "忙",
            "干嘛",
            "干了",
            "在干",
            "做了",
            "都做",
            "看了哪些",
            "聊了",
            "回了谁",
            "up to",
            "what did",
        ]);
    let redraw = has(&[
        "图生图",
        "参考图",
        "重绘",
        "改图",
        "修图",
        "换背景",
        "换个背景",
        "换成水彩",
        "转绘",
        "重新画",
        "image edit",
        "edit this image",
        "img2img",
        "image-to-image",
        "redraw",
    ]) || (has(&["这张", "那张", "原图", "照片", "图片", "头像", "这幅"])
        && has(&[
            "改成",
            "换成",
            "变成",
            "改一下",
            "画成",
            "风格",
            "去掉",
            "背景",
            "加上",
            "改为",
            "换个",
        ]));
    let mut scored = [
        (
            super::IMAGE_GENERATE,
            if redraw {
                12
            } else if has(&[
                "画一",
                "画个",
                "画张",
                "画只",
                "画幅",
                "帮我画",
                "绘制",
                "生图",
                "出图",
                "配图",
                "插画",
                "生成图",
                "图片生成",
                "做一张图",
                "draw",
                "paint",
                "sketch",
                "generate image",
                "generate an image",
                "create image",
                "create an image",
                "make an image",
            ]) {
                10
            } else {
                0
            },
        ),
        (
            "web_fetch",
            if url && open
                || has(&[
                    "访问官网",
                    "打开官网",
                    "去官网",
                    "打开网站",
                    "访问网站",
                    "浏览网页",
                ])
            {
                10
            } else if url || web && open || text == "url" {
                7
            } else {
                0
            },
        ),
        (
            "audio_transcribe",
            if has(&["转写", "听录音", "语音转文字", "transcribe"]) {
                10
            } else {
                0
            },
        ),
        (
            "mcp_list",
            if has(&["mcp", "外接工具", "扩展服务"]) {
                10
            } else {
                0
            },
        ),
        (
            "workspace_document",
            if has(&[".pdf", ".docx", ".xlsx", "读文档", "读表格", "读取文档"]) {
                10
            } else {
                0
            },
        ),
        (
            "workspace_image",
            if has(&[
                "裁剪",
                "缩小图片",
                "转成图片",
                "图片转",
                "格式转换",
                "缩放图片",
            ]) {
                10
            } else {
                0
            },
        ),
        ("workspace_search", if file && find { 9 } else { 0 }),
        (
            "web_download",
            if has(&["下载", "download", "存下来", "拉下来", "保存到本地", "下下来"])
                && (url || web || file || has(&["github", "release", "安装包", "压缩包", "pdf", "源码", "资源"]))
            {
                10
            } else {
                0
            },
        ),
        (
            "workspace_move",
            if has(&["移动", "重命名", "改名", "挪到", "移到", "move", "rename"])
                && (file || has(&["download", "collections", "notes", "目录", "长期"]))
            {
                9
            } else {
                0
            },
        ),
        (
            "workspace_archive",
            if has(&["归档", "软删除", "删掉", "删除", "清理掉", "archive", "remove", "delete"])
                && (file || has(&["notes", "collections", "草稿", "笔记", "文件"]))
            {
                8
            } else {
                0
            },
        ),
        (
            "workspace_edit",
            if has(&["修改", "编辑", "改一下", "替换", "更新", "edit", "replace"])
                && (file || has(&["笔记", "notes", "collections", "清单", "文档"]))
            {
                8
            } else {
                0
            },
        ),
        (
            "workspace_list",
            if (file && has(&["列出", "有哪些", "有什么", "有啥", "目录", "list", "ls "]))
                || has(&["download/", "notes/", "collections/", "下载目录", "工作区里"])
            {
                6
            } else {
                0
            },
        ),
        ("workspace_read", if file && open { 6 } else { 0 }),
        (
            "workspace_write",
            if has(&["收藏网址", "收藏文章", "写笔记", "整理笔记", "保存笔记"])
                || file && has(&["写入", "新建", "创建", "写个", "write", "create"])
            {
                7
            } else {
                0
            },
        ),
        (
            "workspace_upload",
            if file && has(&["发我", "发给", "上传", "upload", "send"]) {
                8
            } else {
                0
            },
        ),
        (
            "web_search",
            if (current && info)
                || (find && web && !url)
                || has(&["联网", "上网", "网上", "online"])
            {
                7
            } else {
                0
            },
        ),
        ("memory_search", if own { 8 } else { 0 }),
        (
            "history_search",
            if !own
                && has(&["之前", "刚才", "上次", "那天", "刚刚", "earlier"])
                && has(&["说", "发", "聊", "提到", "消息", "sent", "said"])
            {
                7
            } else {
                0
            },
        ),
    ];
    scored.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
    scored
        .into_iter()
        .filter_map(|(name, score)| (score > 0).then_some(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn combines_cues_without_a_fixed_phrase() {
        for (text, first) in [
            ("帮我在笔记里找一下那段话", "workspace_search"),
            ("看看 https://example.org 到底讲啥", "web_fetch"),
            ("把这份笔记发给我", "workspace_upload"),
            ("今天杭州天气如何", "web_search"),
            ("去 github.com 看看", "web_fetch"),
            ("你昨天吃完饭在忙什么", "memory_search"),
            ("把这张图改成水彩风", "image_generate"),
            ("用参考图换个背景", "image_generate"),
            ("裁剪图片", "workspace_image"),
        ] {
            assert_eq!(rank(text).first(), Some(&first));
        }
        assert!(rank("我今天吃得很好").is_empty());
    }
}
