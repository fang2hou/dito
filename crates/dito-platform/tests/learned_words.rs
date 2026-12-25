//! What a user's edits teach the wordbook, with the readings macOS gives: corrected words are suggested, and ordinary
//! rewrites are not.
#![cfg(target_os = "macos")]

use dito_core::controller::CorrectionSource;
use dito_core::i18n::Lang;
use dito_core::wordbook_learn::extract_candidates;
use dito_platform::insert::MacCorrections;

use Lang::{En, Ja, Zh};

fn learned(lang: Lang, inserted: &str, edited: &str) -> Vec<(String, Option<String>)> {
    let reading = |text: &str| MacCorrections.reading(text, Some(lang));
    extract_candidates(inserted, inserted, edited, &[], Some(lang), &reading)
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
    (Ja, "佐々木さんに確認をお願いします。", "笹木さんに確認をお願いします。", "笹木", Some("佐々木")),
    (Ja, "明日は畑中さんに確認します。", "明日は田中さんに確認します。", "田中", Some("畑中")),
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
    (Ja, "ギットハブに上げておきます。", "GitHubに上げておきます。", "GitHub", Some("ギットハブ")),
    (Ja, "バーセルで公開しました。", "Vercelで公開しました。", "Vercel", Some("バーセル")),
    (
        Ja,
        "インフォーメーションの担当です。",
        "インフォメーションの担当です。",
        "インフォメーション",
        Some("インフォーメーション"),
    ),
    (Ja, "ポストグレスを更新しました。", "Postgresを更新しました。", "Postgres", Some("ポストグレス")),
    (
        Ja,
        "ディトで入力すると速いです。",
        "Ditoで入力すると速いです。明日の資料もあとで送ります。",
        "Dito",
        Some("ディト"),
    ),
    (Ja, "cloudのモデルを使います。", "Claudeのモデルを使います。", "Claude", Some("cloud")),
    (Zh, "我们用奎文模型做了测试。", "我们用Qwen模型做了测试。", "Qwen", Some("奎文")),
    (Zh, "请把资料发给张伟。", "请把资料发给章伟。", "章伟", Some("张伟")),
    (
        En,
        "Let's have a one on one tomorrow morning.",
        "Let's have a 1on1 tomorrow morning.",
        "1on1",
        Some("one on one"),
    ),
    (En, "Push the branch to github before lunch.", "Push the branch to GitHub before lunch.", "GitHub", None),
    (En, "I asked cloud to write the summary.", "I asked Claude to write the summary.", "Claude", Some("cloud")),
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
        Some("cooper netties"),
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
    (Ja, "meetingに出ます。", "会議に出ます。"),
    (Zh, "明天有meeting要开。", "明天有会议要开。"),
];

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
