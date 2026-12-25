//! What a user's edits teach the wordbook, with the readings macOS gives: corrected words are suggested, and ordinary
//! rewrites are not.
#![cfg(target_os = "macos")]

use std::io::{Write, stderr};
use std::ptr::null_mut;

use dito_core::i18n::Lang;
use dito_core::spoken_forms::normalize_entries;
use dito_core::store::WordbookEntry;
use dito_core::wordbook_learn::extract_candidates;
use dito_platform::insert::MacCorrections;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSRange, NSString};

use Lang::{En, Ja, Zh};

fn learned(lang: Lang, inserted: &str, edited: &str) -> Vec<(String, Option<String>)> {
    extract_candidates(inserted, inserted, edited, &[], Some(lang), &MacCorrections)
        .into_iter()
        .map(|found| (found.term, found.spoken_form))
        .collect()
}

/// The language, the inserted text, the text the user left, the term and what was heard for it.
const CORRECTIONS: &[(Lang, &str, &str, &str, Option<&str>)] = &[
    (
        Ja,
        "ノースウインドの資料を今日中に送ります。",
        "Northwindの資料を今日中に送ります。",
        "Northwind",
        Some("ノースウインド"),
    ),
    (Ja, "ササキさんに確認をお願いします。", "笹木さんに確認をお願いします。", "笹木", Some("ササキ")),
    (Ja, "佐々木さんに確認をお願いします。", "笹木さんに確認をお願いします。", "笹木", None),
    (Ja, "明日は畑中さんに確認します。", "明日は田中さんに確認します。", "田中", None),
    (
        Ja,
        "クーバネティスの設定を見直しました。",
        "Kubernetesの設定を見直しました。",
        "Kubernetes",
        Some("クーバネティス"),
    ),
    (Ja, "ファブリカンの担当者に連絡します。", "Fabrikamの担当者に連絡します。", "Fabrikam", Some("ファブリカン")),
    (Ja, "明日のミーティングに出ます。", "明日のMTGに出ます。", "MTG", Some("ミーティング")),
    (Ja, "クロードに聞いてみました。", "Claudeに聞いてみました。", "Claude", Some("クロード")),
    (Ja, "ギットハブに上げておきます。", "GitHubに上げておきます。", "GitHub", None),
    (Ja, "バーセルで公開しました。", "Vercelで公開しました。", "Vercel", Some("バーセル")),
    (Ja, "ポストグレスを更新しました。", "Postgresを更新しました。", "Postgres", Some("ポストグレス")),
    (
        Ja,
        "ディトで入力すると速いです。",
        "Ditoで入力すると速いです。明日の資料もあとで送ります。",
        "Dito",
        Some("ディト"),
    ),
    (Ja, "cloudのモデルを使います。", "Claudeのモデルを使います。", "Claude", None),
    (Zh, "我们用小米手机做了测试。", "我们用Xiaomi手机做了测试。", "Xiaomi", None),
    (Zh, "我们用奎文模型做了测试。", "我们用Qwen模型做了测试。", "Qwen", Some("奎文")),
    (
        En,
        "Let's have a one on one tomorrow morning.",
        "Let's have a 1on1 tomorrow morning.",
        "1on1",
        Some("one on one"),
    ),
    (En, "Push the branch to github before lunch.", "Push the branch to GitHub before lunch.", "GitHub", None),
    (En, "I asked cloud to write the summary.", "I asked Claude to write the summary.", "Claude", None),
    (
        En,
        "We rewrote the parser in c plus plus last year.",
        "We rewrote the parser in C++ last year.",
        "C++",
        Some("c plus plus"),
    ),
    (
        En,
        "Deploy it on cooper netties next week please.",
        "Deploy it on Kubernetes next week please.",
        "Kubernetes",
        None,
    ),
    (
        En,
        "Please ping fangzhou about the build today.",
        "Please ping fang2hou about the build today.",
        "fang2hou",
        Some("fangzhou"),
    ),
];

/// Edits that say something else, or the same thing in another way.
const REWRITES: &[(Lang, &str, &str)] = &[
    // Another day, number or direction.
    (Ja, "今日の会議は三時からです。", "明日の会議は三時からです。"),
    (Ja, "今週の資料を送ります。", "来週の資料を送ります。"),
    (Ja, "来週の資料を送ります。", "毎週の資料を送ります。"),
    (Ja, "先月の売上をまとめます。", "今月の売上をまとめます。"),
    (Ja, "火曜日までに返事をします。", "木曜日までに返事をします。"),
    (Ja, "午前の会議に出ます。", "午後の会議に出ます。"),
    (Ja, "二回目の確認です。", "三回目の確認です。"),
    (Ja, "社内の方に共有します。", "社外の方に共有します。"),
    (Ja, "会議は3時からです。", "会議は4時からです。"),
    (Ja, "Q3の数字を見ます。", "Q4の数字を見ます。"),
    // Politeness, endings and particles.
    (Ja, "資料を確認します。", "資料を確認いたします。"),
    (Ja, "資料を確認する。", "資料を確認します。"),
    (Ja, "資料を送ってください。", "資料を送っていただけますか。"),
    (Ja, "明日は行けないと思う。", "明日は行けないと思います。"),
    (Ja, "資料は私が送ります。", "資料を私が送ります。"),
    (Ja, "会議に参加します。", "会議へ参加します。"),
    (Ja, "了解です。", "承知しました。"),
    (Ja, "お願いします。", "お願い致します。"),
    // Another word for it.
    (Ja, "会議の資料を送ります。", "ミーティングの資料を送ります。"),
    (Ja, "ミーティングの資料を送ります。", "会議の資料を送ります。"),
    (Ja, "資料を確認しました。", "資料を拝見しました。"),
    (Ja, "問題を開発しました。", "問題を解決しました。"),
    (Ja, "テスト環境で確認します。", "本番環境で確認します。"),
    (Ja, "テストを直しました。", "テキストを直しました。"),
    (Ja, "データを送ります。", "資料を送ります。"),
    (Ja, "データを送ります。", "データーを送ります。"),
    (Ja, "サーバーを止めます。", "サーバを止めます。"),
    (Ja, "インフォーメーションの担当です。", "インフォメーションの担当です。"),
    (Ja, "カウントを確認します。", "アカウントを確認します。"),
    (Ja, "コードを確認します。", "カードを確認します。"),
    (Ja, "部長に相談します。", "課長に相談します。"),
    (Ja, "メールを受信しました。", "メールを送信しました。"),
    (Ja, "田中さんに相談します。", "鈴木さんに相談します。"),
    (Ja, "リリースの予定を共有します。", "公開の予定を共有します。"),
    (Ja, "確認をお願いします。", "OKをお願いします。"),
    (Ja, "来週の会議について話します。", "next weekの会議について話します。"),
    // Words that look or sound close, but not the same.
    (Ja, "納期を延長します。", "納期を延期します。"),
    (Ja, "価格を確認します。", "価値を確認します。"),
    (Ja, "会社に行きます。", "会場に行きます。"),
    (Ja, "電車で行きます。", "電話で行きます。"),
    (Ja, "計画を検討します。", "計画を検証します。"),
    (Ja, "書類を提出します。", "書類を提供します。"),
    (Ja, "大阪に出張します。", "東京に出張します。"),
    (Ja, "レポートを出します。", "レビューを出します。"),
    (Ja, "パソコンで見ます。", "PCで見ます。"),
    (Ja, "APIの仕様です。", "UIの仕様です。"),
    (Zh, "我想买这个产品。", "我想卖这个产品。"),
    (Zh, "功能已经上线。", "功能已经下线。"),
    (Zh, "客户明天到公司。", "客人明天到公司。"),
    (En, "Can you call John after lunch?", "Can you call Jane after lunch?"),
    (En, "The API returns an error today.", "The SDK returns an error today."),
    (En, "This is a small issue for us.", "This is a Small Issue for us."),
    (En, "We went their after the call.", "We went there after the call."),
    // Writing kana as characters or the other way round.
    (Ja, "そのことを話します。", "その事を話します。"),
    (Ja, "明日できると思います。", "明日出来ると思います。"),
    (Ja, "画面が綺麗です。", "画面がキレイです。"),
    (Ja, "携帯に連絡します。", "ケータイに連絡します。"),
    // Added, removed and moved text, and punctuation.
    (Ja, "資料を送ります。", "資料を送ります。確認をお願いします。"),
    (Ja, "資料を送ります。", "お疲れ様です。資料を送ります。"),
    (Ja, "資料を送ります。確認をお願いします。", "資料を送ります。"),
    (Ja, "今日の資料を送ります。", "資料を送ります。"),
    (Ja, "明日の会議ですが、資料は後で送ります。", "明日の会議ですが資料は、後で送ります"),
    (Ja, "資料は明日送ります。", "明日資料は送ります。"),
    (Ja, "今日は晴れて暖かいです。", "明日は雨で寒いでしょう。"),
    // An input method still composing.
    (Ja, "ディトで入力します。", "でぃtで入力します。"),
    (Ja, "ディトで入力します。", "Ｄｉｔで入力します。"),
    (Zh, "我们用奎文模型测试。", "我们用kui'wen模型测试。"),
    (Zh, "我明天去北京。", "我mingtian去北京。"),
    // Chinese.
    (Zh, "他说明天来开会。", "她说明天来开会。"),
    (Zh, "他们明天来开会。", "她们明天来开会。"),
    (Zh, "我明天去开会。", "我今天去开会。"),
    (Zh, "会议改到下周三。", "会议改到下周四。"),
    (Zh, "麻烦你确认一下。", "麻烦您确认一下。"),
    (Zh, "这样可以吗？", "这样可以吧？"),
    (Zh, "我把资料发给你。", "我将资料发给你。"),
    (Zh, "请确认一下资料。", "请检查一下资料。"),
    (Zh, "请把文件发给我。", "请把资料发给我。"),
    (Zh, "我们开会讨论。", "我们开会讨论一下，再决定时间。"),
    (Zh, "他开心的笑了。", "他开心地笑了。"),
    (Zh, "我先吃饭再回复。", "我先做饭再回复。"),
    // English.
    (En, "We should ship it on Monday.", "We should ship it on Friday."),
    (En, "The meeting is in March this year.", "The meeting is in May this year."),
    (En, "Please send me the report today.", "Please send us the report today."),
    (En, "I will check the report later.", "I'll check the report later."),
    (En, "We dont need the report today.", "We don't need the report today."),
    (En, "We need the big report today.", "We need the full report today."),
    (En, "Put the files over their for now.", "Put the files over there for now."),
    (En, "This will effect the whole team.", "This will affect the whole team."),
    (En, "the plan is ready for review now", "The plan is ready for review now"),
    (En, "We need the weekly report today.", "We need the Weekly Report today."),
    (En, "We really need the report today.", "We REALLY need the report today."),
    (En, "This is not the final version.", "This is NOT the final version."),
    (En, "We met the German team last week.", "We met the Germany team last week."),
    (En, "Please ask Alice about the budget.", "Please ask Bruce about the budget."),
    (En, "We deployed version v2 last night.", "We deployed version v3 last night."),
    (En, "Send it to the team this week.", "Send it to the Design team this week."),
    (En, "Thanks for the quick answer yesterday.", "Thank you for the quick answer yesterday."),
    (En, "My brother and me went there.", "My brother and I went there."),
    // English words in Japanese and Chinese text.
    (Ja, "今日deployします。", "今日deployedします。"),
    (Ja, "資料をshareします。", "資料をuploadします。"),
    (Ja, "testを書きます。", "textを書きます。"),
    (Ja, "ミーティングに出ます。", "meetingに出ます。"),
    (Zh, "我们的server挂了。", "我们的service挂了。"),
    (Ja, "meetingに出ます。", "会議に出ます。"),
    (Zh, "明天有meeting要开。", "明天有会议要开。"),
];

/// Two ordinary words that sound the same, each in a sentence as recognition wrote it and as the user left it.
const HOMOPHONES: &[(Lang, &str, &str)] = &[
    (Ja, "それ意外の方法を探します。", "それ以外の方法を探します。"),
    (Ja, "来週は話す機械があります。", "来週は話す機会があります。"),
    (Ja, "新しい使用を共有します。", "新しい仕様を共有します。"),
    (Ja, "来月に移動が決まりました。", "来月に異動が決まりました。"),
    (Ja, "用件を定義します。", "要件を定義します。"),
    (Ja, "部長の支持に従います。", "部長の指示に従います。"),
    (Ja, "質問に解答します。", "質問に回答します。"),
    (Ja, "昨日を追加しました。", "機能を追加しました。"),
    (Ja, "書類を作製します。", "書類を作成します。"),
    (Ja, "原稿を構成します。", "原稿を校正します。"),
    (Ja, "価格を回訂します。", "価格を改定します。"),
    (Ja, "規約を改定しました。", "規約を改訂しました。"),
    (Ja, "内容を保障します。", "内容を保証します。"),
    (Ja, "対照の部署に送ります。", "対象の部署に送ります。"),
    (Ja, "過程を説明します。", "課程を説明します。"),
    (Ja, "意思が固いです。", "意志が固いです。"),
    (Ja, "関心しました。", "感心しました。"),
    (Ja, "紹介をかけます。", "照会をかけます。"),
    (Ja, "以上がありました。", "異常がありました。"),
    (Ja, "公開しています。", "後悔しています。"),
    (Ja, "期間システムです。", "基幹システムです。"),
    (Ja, "感謝さんに説明します。", "患者さんに説明します。"),
    (Ja, "汽車さんに説明します。", "記者さんに説明します。"),
    (Ja, "鋭業部長に相談します。", "営業部長に相談します。"),
    (Zh, "这个任务必需完成。", "这个任务必须完成。"),
    (Zh, "请确认事件。", "请确认时间。"),
    (Zh, "我想使用一下这个产品。", "我想试用一下这个产品。"),
    (Zh, "我们公式已经批准了。", "我们公司已经批准了。"),
    (Zh, "这个权力属于用户。", "这个权利属于用户。"),
    (Zh, "他的反映很快。", "他的反应很快。"),
    (Zh, "请先登陆系统。", "请先登录系统。"),
    (Zh, "这个帐号有问题。", "这个账号有问题。"),
    (Zh, "这是最优的方按。", "这是最优的方案。"),
    (Zh, "我们需要制定人员。", "我们需要指定人员。"),
    (Zh, "他的权利很大。", "他的权力很大。"),
    (Zh, "请截至收集。", "请截止收集。"),
    (Zh, "这个形式很严重。", "这个形势很严重。"),
    (Zh, "数据以经更新。", "数据已经更新。"),
    (Zh, "这个问题有影象。", "这个问题有影响。"),
    (Zh, "我们再高锋处等。", "我们再高峰处等。"),
    (Zh, "这个问题和高锋有关。", "这个问题和高峰有关。"),
    (Zh, "毛力已经确认了。", "毛利已经确认了。"),
];

/// Names with an end that is not certain.
const UNCLEAR_NAMES: &[(Lang, &str, &str)] = &[
    (Ja, "明日は伊藤健一さんに確認します。", "明日は伊藤賢一さんに確認します。"),
    (Ja, "明日田中さんに確認します。", "明日田仲さんに確認します。"),
    (Zh, "请张伟明确认一下。", "请章伟明确认一下。"),
];

/// A name as recognition wrote it and as the user left it, with the same sound.
const CHINESE_NAMES: &[(&str, &str)] = &[
    ("李静", "李婧"),
    ("王磊", "王蕾"),
    ("陈晨", "陈辰"),
    ("周婷", "周亭"),
    ("张伟明", "章伟明"),
    ("张伟", "章伟"),
    ("刘阳", "刘洋"),
    ("赵敏", "赵旻"),
    ("徐静", "徐婧"),
    ("黄山", "黄珊"),
    ("林珊", "林姗"),
    ("吴浩", "吴昊"),
    ("胡月", "胡玥"),
    ("何影", "何颖"),
    ("宋家", "宋佳"),
    ("冯露", "冯璐"),
    ("陈希", "陈曦"),
    ("袁圆", "袁媛"),
    ("张小文", "张晓雯"),
    ("王子涵", "王梓涵"),
    ("李思奇", "李思琪"),
    ("陈雨彤", "陈雨桐"),
    ("刘子萱", "刘子轩"),
    ("黄家怡", "黄嘉怡"),
    ("孙浩然", "孙皓然"),
];
const CHINESE_PLACES: &[(&str, &[&str])] = &[
    ("start", &["{}说可以。", "{}明天来公司。", "{}负责这个项目。"]),
    (
        "middle",
        &[
            "明天和{}开会。",
            "我已经跟{}说过了。",
            "这个需求找{}确认。",
            "请联系{}处理。",
            "我觉得{}的方案更好。",
            "明天{}来。",
        ],
    ),
    ("end", &["请把资料发给{}。", "这件事你问一下{}。", "负责人是{}。"]),
    ("title", &["请{}老师确认一下。", "{}经理已经同意了。"]),
];

const JAPANESE_NAMES: &[(&str, &str)] = &[
    ("田中", "田仲"),
    ("佐々木", "笹木"),
    ("斉藤", "齋藤"),
    ("渡辺", "渡邉"),
    ("伊藤", "伊東"),
    ("河合", "川合"),
    ("太田", "大田"),
    ("阿部", "安部"),
    ("吉沢", "吉澤"),
    ("新井", "荒井"),
    ("菊池", "菊地"),
    ("中島", "中嶋"),
];
const JAPANESE_PLACES: &[(&str, &[&str])] = &[
    ("start", &["{}さんに確認をお願いします。", "{}部長に相談します。"]),
    ("middle", &["明日は{}さんに確認します。", "資料を{}様に送ります。", "それは、{}先生の担当です。"]),
    ("end", &["資料の担当は{}さん。", "この件の相談先は{}課長です。"]),
];

/// Katakana that is an ordinary word, a term it may be corrected to, and a later sentence with the ordinary word.
const LOANWORDS: &[(&str, &str, &str)] = &[
    ("テスト", "Test", "テストをします。"),
    ("モデル", "Model", "モデルを選びます。"),
    ("モデル", "Model 3", "モデルを選びます。"),
    ("コード", "Code", "コードを書きます。"),
    ("カーソル", "Cursor", "カーソルを動かします。"),
    ("カーソル", "Cursor AI", "カーソルを動かします。"),
    ("ラスト", "Rust", "ラスト一件です。"),
    ("ズーム", "Zoom", "画面をズームします。"),
    ("ゴー", "Go", "ゴールを決めます。"),
    ("スラック", "Slack", "スラックスを買います。"),
    ("アップル", "Apple", "アップルパイを食べます。"),
    ("ミート", "Meet", "ミートボールを食べます。"),
    ("タスク", "Tasks", "タスクを終えます。"),
    ("ノーション", "Notion", "ノーションが広まりました。"),
    ("コードレビュー", "Code Review", "コードレビューをします。"),
    ("ミーティングルーム", "MeetingRoom", "ミーティングルームを予約します。"),
    ("データベース", "DataBase", "データベースを更新します。"),
];
/// Katakana for a name that is no dictionary word, or only next to a part that is none.
const LATIN_NAMES: &[(&str, &str)] = &[
    ("フィグマ", "Figma"),
    ("ジラ", "Jira"),
    ("バーセル", "Vercel"),
    ("データドッグ", "Datadog"),
    ("クロード", "Claude"),
    ("ジェミニ", "Gemini"),
    ("クロードコード", "Claude Code"),
    ("ネクストジェイエス", "Next.js"),
];

/// Later dictations that use the words the corrections replaced, as ordinary words.
const LATER: &[(Lang, &str)] = &[
    (Ja, "意外な結果でした。"),
    (Ja, "工場の機械が止まりました。"),
    (Ja, "昨日の使用量を確認します。"),
    (Ja, "田中さんと佐々木さんに連絡します。"),
    (Ja, "移動の用件で電話します。"),
    (Ja, "オンライン会議のガイドラインです。"),
    (Ja, "データベースの担当に連絡します。"),
    (Zh, "昨天的安全事件已经处理。"),
    (Zh, "王磊明天来，李静和张伟不来。"),
    (Zh, "这个公式的使用很简单。"),
    (Zh, "我去黄山，宋家的人也去。"),
    (En, "The cloud costs are high this month."),
    (En, "We asked them to push it before lunch."),
];

fn at_places<'a>(
    names: &'a [(&'a str, &'a str)],
    places: &'a [(&'a str, &'a [&'a str])],
) -> impl Iterator<Item = (&'a str, String, String, &'a str)> {
    places.iter().flat_map(move |&(place, sentences)| {
        sentences.iter().flat_map(move |sentence| {
            names
                .iter()
                .map(move |&(heard, name)| (place, sentence.replace("{}", heard), sentence.replace("{}", name), name))
        })
    })
}

/// macOS downloads the model with its Chinese language data, so a Mac may lack it, as the CI runner does.
fn has_chinese_name_model() -> bool {
    let (scheme, text) = (NSString::from_str("NameType"), NSString::from_str("我和张伟开会。"));
    // SAFETY: the selectors and argument types are those of `NLTagger` in the macOS SDK, the index is inside the string
    // that was set, and a null token range is allowed.
    let tag: Option<Retained<NSString>> = unsafe {
        let tagger: Retained<AnyObject> =
            msg_send![msg_send![class!(NLTagger), alloc], initWithTagSchemes: &*NSArray::from_slice(&[&*scheme])];
        let _: () = msg_send![&tagger, setString: &*text];
        let whole = NSRange::new(0, text.length());
        let _: () = msg_send![&tagger, setLanguage: &*NSString::from_str("zh-Hans"), range: whole];
        msg_send![&tagger, tagAtIndex: 2usize, unit: 0isize, scheme: &*scheme, tokenRange: null_mut::<NSRange>()]
    };
    tag.is_some_and(|tag| tag.to_string() == "PersonalName")
}

/// How many names are found at each place. A suggestion that is not the whole name, or that has a spoken form, fails.
fn found_names(lang: Lang, names: &[(&str, &str)], places: &[(&str, &[&str])]) -> Vec<(String, usize, usize)> {
    let mut counts: Vec<(String, usize, usize)> = Vec::new();
    for (place, inserted, edited, name) in at_places(names, places) {
        let found = learned(lang, &inserted, &edited);
        assert!(found.is_empty() || found == [(name.to_owned(), None)], "{edited}: {found:?}");
        if counts.last().is_none_or(|(last, ..)| last != place) {
            counts.push((place.to_owned(), 0, 0));
        }
        let (_, hits, all) = counts.last_mut().unwrap();
        *hits += found.len();
        *all += 1;
    }
    counts
}

#[test]
fn a_corrected_name_is_suggested_whole_wherever_it_stands() {
    for (lang, names, places) in [(Ja, JAPANESE_NAMES, JAPANESE_PLACES), (Zh, CHINESE_NAMES, CHINESE_PLACES)] {
        let counts = found_names(lang, names, places);
        println!("{lang:?} {counts:?}");
        let can_find = lang == Ja || has_chinese_name_model();
        if !can_find {
            // Written past the test harness, which hides the output of a test that passes.
            writeln!(stderr(), "skipped: this Mac lacks the Chinese name model, so found names are not counted")
                .unwrap();
        }
        assert!(!can_find || counts.iter().all(|(_, hits, all)| hits * 4 >= all * 3), "{lang:?} {counts:?}");
    }
}

#[test]
fn a_name_is_not_suggested_when_its_ends_are_unclear() {
    for &(lang, inserted, edited) in UNCLEAR_NAMES {
        assert_eq!(learned(lang, inserted, edited), [], "{edited}");
    }
}

#[test]
fn an_ordinary_word_that_sounds_the_same_is_not_suggested() {
    let wrong: Vec<_> = HOMOPHONES
        .iter()
        .map(|&(lang, inserted, edited)| (edited, learned(lang, inserted, edited)))
        .filter(|(_, found)| !found.is_empty())
        .collect();
    assert!(wrong.is_empty(), "{} of {}: {wrong:#?}", wrong.len(), HOMOPHONES.len());
}

#[test]
fn no_added_suggestion_changes_an_ordinary_sentence() {
    let corrections = CORRECTIONS.iter().map(|&(lang, inserted, edited, ..)| (lang, inserted.into(), edited.into()));
    let homophones = HOMOPHONES.iter().map(|&(lang, inserted, edited)| (lang, inserted.into(), edited.into()));
    let japanese = at_places(JAPANESE_NAMES, JAPANESE_PLACES).map(|(_, inserted, edited, _)| (Ja, inserted, edited));
    let chinese = at_places(CHINESE_NAMES, CHINESE_PLACES).map(|(_, inserted, edited, _)| (Zh, inserted, edited));
    let edits: Vec<(Lang, String, String)> = corrections.chain(homophones).chain(japanese).chain(chinese).collect();
    let wordbook: Vec<WordbookEntry> = edits
        .iter()
        .flat_map(|(lang, inserted, edited)| {
            learned(*lang, inserted, edited).into_iter().map(|(term, heard)| WordbookEntry {
                term,
                lang: heard.as_ref().map(|_| *lang),
                spoken: heard.into_iter().collect(),
            })
        })
        .collect();
    assert!(wordbook.len() > CORRECTIONS.len());
    let ordinary = LATER.iter().map(|&(lang, text)| (lang, text));
    let left_alone = HOMOPHONES.iter().flat_map(|&(lang, inserted, edited)| [(lang, inserted), (lang, edited)]);
    let rewritten = REWRITES.iter().map(|&(lang, _, edited)| (lang, edited));
    for (lang, text) in ordinary.chain(left_alone).chain(rewritten) {
        // The one word that is meant to change: who writes `MTG` for it wants that everywhere.
        let expected = text.replace("ミーティング", "MTG");
        assert_eq!(normalize_entries(text, &wordbook, Some(lang)), expected);
    }
}

#[test]
fn katakana_is_a_spoken_form_only_for_a_term_that_is_no_dictionary_word() {
    let corrected = |heard: &str, term: &str| {
        learned(Ja, &format!("今日は{heard}の話をします。"), &format!("今日は{term}の話をします。"))
    };
    for &(heard, term, later) in LOANWORDS {
        let found = corrected(heard, term);
        let spoken: Vec<String> = found.iter().filter_map(|(_, form)| form.clone()).collect();
        let added = WordbookEntry { term: term.into(), spoken, lang: Some(Ja) };
        assert_eq!(normalize_entries(later, &[added], Some(Ja)), later);
        assert_eq!(found, [(term.to_owned(), None)]);
    }
    for &(heard, name) in LATIN_NAMES {
        assert_eq!(corrected(heard, name), [(name.to_owned(), Some(heard.to_owned()))]);
    }
}

#[test]
fn corrected_words_are_suggested_with_what_was_heard() {
    let missed: Vec<_> = CORRECTIONS
        .iter()
        .map(|&(lang, inserted, edited, term, heard)| {
            (edited, vec![(term.to_owned(), heard.map(str::to_owned))], learned(lang, inserted, edited))
        })
        .filter(|(_, expected, found)| expected != found)
        .collect();
    assert!(missed.is_empty(), "{missed:#?}");
}

#[test]
fn ordinary_rewrites_are_not_suggested() {
    let wrong: Vec<_> = REWRITES
        .iter()
        .map(|&(lang, inserted, edited)| (edited, learned(lang, inserted, edited)))
        .filter(|(_, found)| !found.is_empty())
        .collect();
    assert!(wrong.is_empty(), "{} of {}: {wrong:#?}", wrong.len(), REWRITES.len());
}
