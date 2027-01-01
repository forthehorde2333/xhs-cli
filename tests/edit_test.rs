//! Task 5: edit_api 纯函数合并与只读原稿拉取测试。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use xhs_cli::edit_api::{
    EditOptions, fetch_editable_note, merge_edit_payload, parse_note_id_arg, validate_edit_opts,
};
use xhs_cli::error::{ErrorKind, exit_code_of};
use xhs_cli::session::{Session, build_session};

fn fixture_original() -> Value {
    json!({
        "id": "note123",
        "type": "normal",
        "title": "原标题",
        "desc": "原正文 #旧话题[话题]#",
        "privacy": {"type": 0, "op_type": 1},
        "images_list": [{"fileid": "f1", "width": 800, "height": 600, "url": "https://ci.xiaohongshu.com/x"}],
        "hash_tag": [{"id": "old-t", "name": "旧话题", "type": "topic"}],
        "ats": [],
        "post_loc": {"id": "loc1", "name": "上海"},
        "business_binds": "{\"version\":1,\"noteCollectionBind\":{\"id\":\"c1\"},\"userDeclarationBind\":{\"origin\":2}}"
    })
}

fn fixture_binds() -> Value {
    json!({"version":1,"noteId":0,"noteCollectionBind":{"id":"c1"},"userDeclarationBind":{"origin":2},"optionRelationList":[]})
}

#[test]
fn merge_only_title_keeps_desc_images_privacy_and_binds() {
    let orig = fixture_original();
    let opts = EditOptions { title: Some("新标题".to_string()), ..Default::default() };
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &[], None).unwrap();
    assert_eq!(v["common"]["title"], "新标题");
    assert_eq!(v["common"]["desc"], "原正文 #旧话题[话题]#");
    assert!(v["image_info"].is_object(), "image_info 必须是对象: {}", v["image_info"]);
    let imgs = v["image_info"]["images"].as_array().expect("image_info.images 数组");
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0]["file_id"], "f1");
    assert!(imgs[0].get("fileid").is_none(), "不应保留 fileid 键: {}", imgs[0]);
    assert_eq!(v["common"]["privacy_info"]["type"], 0);
    let bb = v["common"]["business_binds"].as_str().unwrap();
    let bbv: Value = serde_json::from_str(bb).unwrap();
    assert!(bbv.is_object(), "common.business_binds 必须是对象 JSON: {bb}");
    assert_eq!(bbv["noteCollectionBind"]["id"], "c1", "bb={bb}");
    assert!(v.get("business_binds").is_none(), "顶层不得出现 business_binds");
    assert!(v.get("location").is_none(), "顶层不得出现 location");
    assert_eq!(v["common"]["post_loc"]["id"], "loc1");
    assert_eq!(v["common"]["note_id"], "note123");
    let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["common", "image_info", "video_info"]);
}

#[test]
fn merge_only_text_keeps_title_and_appends_topic_tags() {
    let orig = fixture_original();
    let opts = EditOptions {
        text: Some("新正文".to_string()),
        topics: vec!["咖啡".to_string()],
        ..Default::default()
    };
    let tags = vec![("t9".to_string(), "咖啡".to_string())];
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &tags, None).unwrap();
    let desc = v["common"]["desc"].as_str().unwrap();
    assert!(desc.starts_with("新正文"), "desc={desc}");
    assert!(desc.contains("#咖啡[话题]#"), "desc={desc}");
    assert_eq!(v["common"]["title"], "原标题");
    assert_eq!(v["common"]["hash_tag"], json!([
        {"id": "old-t", "name": "旧话题", "type": "topic"},
        {"id": "t9", "name": "咖啡", "type": "topic"}
    ]));
}

#[test]
fn merge_topic_without_text_uses_original_desc() {
    let orig = fixture_original();
    let opts = EditOptions { topics: vec!["咖啡".to_string()], ..Default::default() };
    let tags = vec![("t9".to_string(), "咖啡".to_string())];
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &tags, None).unwrap();
    let desc = v["common"]["desc"].as_str().unwrap();
    assert!(desc.starts_with("原正文 #旧话题[话题]#"), "desc={desc}");
    assert!(desc.contains("#咖啡[话题]#"), "desc={desc}");
}

#[test]
fn merge_topic_tag_dedup_and_no_id_format() {
    let mut orig = fixture_original();
    orig["desc"] = json!("已有 #咖啡[话题]#");
    let opts = EditOptions { topics: vec!["咖啡".to_string(), "旅行".to_string()], ..Default::default() };
    let tags = vec![("t9".to_string(), "咖啡".to_string()), ("".to_string(), "旅行".to_string())];
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &tags, None).unwrap();
    let desc = v["common"]["desc"].as_str().unwrap();
    assert_eq!(desc.matches("#咖啡[话题]#").count(), 1, "desc={desc}");
    assert!(desc.contains("#旅行#"), "desc={desc}");
    let ht = v["common"]["hash_tag"].as_array().unwrap();
    assert!(ht.iter().any(|x| x["id"] == "t9"), "已解析话题应进 hash_tag: {ht:?}");
    assert!(!ht.iter().any(|x| x["name"] == "旅行"), "降级词不得进 hash_tag: {ht:?}");

    orig["desc"] = json!("");
    let v2 = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &tags, None).unwrap();
    let d2 = v2["common"]["desc"].as_str().unwrap();
    assert!(d2.starts_with("#咖啡[话题]#"), "d2={d2}");
}

#[test]
fn merge_privacy_private_only_changes_type_and_op_type() {
    let mut orig = fixture_original();
    orig["privacy"]["user_ids"] = json!(["u1"]);
    let opts = EditOptions { privacy: Some(1), ..Default::default() };
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &[], None).unwrap();
    assert_eq!(v["common"]["privacy_info"]["type"], 1);
    assert_eq!(v["common"]["privacy_info"]["op_type"], 1);
    assert_eq!(v["common"]["privacy_info"]["user_ids"], json!(["u1"]));
    assert!(v["common"].get("privacy").is_none(), "common 内不得保留旧数值 privacy");
}

#[test]
fn merge_images_none_preserves_original_images_under_image_info_object() {
    let orig = fixture_original();
    let opts = EditOptions::default();
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &[], None).unwrap();
    assert!(v["image_info"].is_object(), "image_info 必须是对象: {}", v["image_info"]);
    let arr = v["image_info"]["images"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["file_id"], "f1");
    assert!(arr[0].get("fileid").is_none());
}

#[test]
fn merge_images_dry_run_uses_placeholder_not_upload() {
    let orig = fixture_original();
    let opts = EditOptions { images: vec![PathBuf::from("a.png")], ..Default::default() };
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &[], None).unwrap();
    assert!(v["image_info"]["images"][0]["file_id"].as_str().unwrap().contains("上传后填充"));
    assert_eq!(v["image_info"]["images"][0]["local_path"], "a.png");
    assert!(v["image_info"]["images"][0]["width"].is_null(), "尺寸解析失败填 null 不填 0");
    assert!(v["image_info"]["images"][0]["height"].is_null());
}

#[test]
fn merge_images_uploaded_replaces_image_info() {
    let orig = fixture_original();
    let opts = EditOptions { images: vec![PathBuf::from("a.png")], ..Default::default() };
    let uploaded = [json!({"file_id": "new-f", "width": 800, "height": 600})];
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &[], Some(&uploaded)).unwrap();
    assert!(v["image_info"].is_object());
    let arr = v["image_info"]["images"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["file_id"], "new-f");
}

#[test]
fn merge_forces_target_note_id() {
    let mut orig = fixture_original();
    orig["id"] = json!("");
    let opts = EditOptions::default();
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &[], None).unwrap();
    assert_eq!(v["common"]["note_id"], "note123");

    let other = fixture_original();
    assert!(merge_edit_payload("other_note", &other, &fixture_binds(), &opts, &[], None).is_err());
}

#[test]
fn merge_rejects_title_over_20_chars_and_empty_title() {
    let orig = fixture_original();
    let t21 = "字".repeat(21);
    let opts1 = EditOptions { title: Some(t21), ..Default::default() };
    assert!(merge_edit_payload("note123", &orig, &fixture_binds(), &opts1, &[], None).is_err());
    assert!(validate_edit_opts(&opts1).is_err());
    let opts2 = EditOptions { title: Some("  ".to_string()), ..Default::default() };
    assert!(merge_edit_payload("note123", &orig, &fixture_binds(), &opts2, &[], None).is_err());
    assert!(validate_edit_opts(&opts2).is_err());
    let opts3 = EditOptions { title: Some("字".repeat(20)), ..Default::default() };
    assert!(merge_edit_payload("note123", &orig, &fixture_binds(), &opts3, &[], None).is_ok());
    assert!(validate_edit_opts(&opts3).is_ok());
}

// Task 8 Step 3: P2a 长度边界矩阵（CJK/emoji/ASCII 在 19/20/21 与 999/1000/1001 边界）
#[test]
fn merge_p2a_length_boundaries_cjk_emoji_and_ascii() {
    let orig = fixture_original();
    for (label, unit) in [("cjk", "字"), ("emoji", "🙂"), ("ascii", "a"), ("mixed", "字🙂a")] {
        for n in [19usize, 20, 21] {
            let title = unit.repeat(n);
            let opts = EditOptions { title: Some(title.clone()), ..Default::default() };
            let res = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &[], None);
            let ok = title.trim().chars().count() <= 20 && !title.trim().is_empty();
            if ok {
                let v = res.unwrap_or_else(|e| panic!("{label} title n={n} 应成功: {e}"));
                assert_eq!(v["common"]["title"], title, "{label} n={n}");
                assert!(validate_edit_opts(&opts).is_ok(), "{label} title n={n}");
            } else {
                let err = res.expect_err(&format!("{label} title n={n} 应失败"));
                assert!(err.starts_with("PARAM:"), "{label} title n={n} err={err}");
                assert!(validate_edit_opts(&opts).is_err(), "{label} title n={n}");
            }
        }
        for n in [999usize, 1000, 1001] {
            let text = unit.repeat(n);
            let opts = EditOptions { text: Some(text.clone()), ..Default::default() };
            let res = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &[], None);
            let ok = text.trim().chars().count() <= 1000 && !text.trim().is_empty();
            if ok {
                let v = res.unwrap_or_else(|e| panic!("{label} desc n={n} 应成功: {e}"));
                assert_eq!(v["common"]["desc"], text, "{label} n={n}");
                assert!(validate_edit_opts(&opts).is_ok(), "{label} desc n={n}");
            } else {
                let err = res.expect_err(&format!("{label} desc n={n} 应失败"));
                assert!(err.starts_with("PARAM:"), "{label} desc n={n} err={err}");
                assert!(validate_edit_opts(&opts).is_err(), "{label} desc n={n}");
            }
        }
    }
    // 首尾空白按 trim 后计数：20 字 + 两侧空白仍合法；21 字 + 空白不合法。
    let t20 = format!("  {}  ", "字".repeat(20));
    let ok = merge_edit_payload("note123", &orig, &fixture_binds(), &EditOptions { title: Some(t20.clone()), ..Default::default() }, &[], None);
    assert!(ok.is_ok(), "trim 后 20 字应合法");
    let t21 = format!("  {}  ", "🙂".repeat(21));
    let err = merge_edit_payload("note123", &orig, &fixture_binds(), &EditOptions { title: Some(t21), ..Default::default() }, &[], None).unwrap_err();
    assert!(err.starts_with("PARAM:"), "err={err}");
    let d1000 = format!("  {}  ", "🙂".repeat(1000));
    let ok2 = merge_edit_payload("note123", &orig, &fixture_binds(), &EditOptions { text: Some(d1000), ..Default::default() }, &[], None);
    assert!(ok2.is_ok(), "trim 后 1000 字应合法");
    let d1001 = format!("  {}  ", "🙂".repeat(1001));
    let err2 = merge_edit_payload("note123", &orig, &fixture_binds(), &EditOptions { text: Some(d1001), ..Default::default() }, &[], None).unwrap_err();
    assert!(err2.starts_with("PARAM:"), "err={err2}");
}

#[test]
fn merge_rejects_desc_over_1000_chars_and_empty_images() {
    let orig = fixture_original();
    let opts1 = EditOptions { text: Some("字".repeat(1001)), ..Default::default() };
    assert!(merge_edit_payload("note123", &orig, &fixture_binds(), &opts1, &[], None).is_err());
    assert!(validate_edit_opts(&opts1).is_err());
    let mut empty_img = fixture_original();
    empty_img["images_list"] = json!([]);
    empty_img["image_info"] = json!({"images": []});
    let opts2 = EditOptions::default();
    assert!(merge_edit_payload("note123", &empty_img, &fixture_binds(), &opts2, &[], None).is_err());
    let flat = json!({"title": "平铺标题", "desc": "正文", "privacy": {"type": 0, "op_type": 1}, "images_list": [{"fileid": "fx", "width": 100, "height": 200}]});
    let v = merge_edit_payload("note123", &flat, &json!([]), &opts2, &[], None).unwrap();
    assert_eq!(v["image_info"]["images"][0]["file_id"], "fx");
    assert_eq!(v["common"]["title"], "平铺标题");
}

#[test]
fn validate_edit_opts_rejects_empty_text_and_bad_image_path() {
    let o1 = EditOptions { text: Some("   ".to_string()), ..Default::default() };
    assert!(validate_edit_opts(&o1).is_err());
    assert!(merge_edit_payload("note123", &fixture_original(), &fixture_binds(), &o1, &[], None).is_err());
    let o2 = EditOptions { images: vec![PathBuf::from("definitely_not_exist_xhs_12345.png")], ..Default::default() };
    assert!(validate_edit_opts(&o2).is_err());
}

#[test]
fn parse_note_id_arg_accepts_url_and_rejects_traversal() {
    let url = "https://www.xiaohongshu.com/explore/note123?xsec_token=abc&xsec_source=pc_search";
    assert_eq!(parse_note_id_arg(url).unwrap(), "note123");
    assert_eq!(parse_note_id_arg("note123").unwrap(), "note123");
    assert_eq!(parse_note_id_arg("  noteABC99  ").unwrap(), "note123".replace("123", "ABC99"));
    assert!(parse_note_id_arg("../abc").is_err());
    assert!(parse_note_id_arg("").is_err());
    assert!(parse_note_id_arg(&"a".repeat(33)).is_err());
}

#[test]
fn merge_numeric_privacy_preserved_when_not_overridden() {
    let mut orig = fixture_original();
    orig.as_object_mut().unwrap().remove("privacy_info");
    orig["privacy"] = json!(1);
    let opts_none = EditOptions::default();
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts_none, &[], None).unwrap();
    assert_eq!(v["common"]["privacy_info"]["type"], 1);
    let opts_pub = EditOptions { privacy: Some(0), ..Default::default() };
    let v2 = merge_edit_payload("note123", &orig, &fixture_binds(), &opts_pub, &[], None).unwrap();
    assert_eq!(v2["common"]["privacy_info"]["type"], 0);
}

#[test]
fn merge_images_never_emit_empty_file_id() {
    let opts = EditOptions::default();
    let orig_urls = json!({"title": "图集", "desc": "文", "privacy": {"type": 0, "op_type": 1}, "images": ["https://example.com/a.jpg"]});
    assert!(merge_edit_payload("note123", &orig_urls, &json!([]), &opts, &[], None).is_err());

    let orig_fid = json!({"title": "图集", "desc": "文", "privacy": {"type": 0, "op_type": 1}, "images_list": [{"fileid": "fid-abc", "width": 720, "height": 960, "trace_id": "tr1"}]});
    let v = merge_edit_payload("note123", &orig_fid, &json!([]), &opts, &[], None).unwrap();
    assert_eq!(v["image_info"]["images"][0]["file_id"], "fid-abc");
    assert_eq!(v["image_info"]["images"][0]["width"], 720);
    assert_eq!(v["image_info"]["images"][0]["trace_id"], "tr1");
}

#[test]
fn merge_business_binds_preserves_object_and_rejects_garbage() {
    let opts = EditOptions { topics: vec!["咖啡".to_string()], ..Default::default() };
    let tags = vec![("t9".to_string(), "咖啡".to_string())];

    // 对象形态（含字符串形态的对象 JSON）原样透传全部键，绝不写入话题
    let obj = json!({"version":1,"noteId":0,"noteCollectionBind":{"id":"c1"},"userDeclarationBind":{"origin":2},"optionRelationList":[]});
    let v = merge_edit_payload("note123", &fixture_original(), &obj, &opts, &tags, None).unwrap();
    let field = v["common"]["business_binds"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(field).unwrap();
    assert_eq!(parsed, obj, "对象应原样透传: {field}");
    assert!(!field.contains("咖啡"), "话题不得写入 business_binds: {field}");
    assert!(v.get("business_binds").is_none(), "顶层不得有 business_binds");

    // 字符串形态的对象 JSON 解析后透传
    let as_str = json!(obj.to_string());
    let v = merge_edit_payload("note123", &fixture_original(), &as_str, &opts, &tags, None).unwrap();
    let parsed2: Value = serde_json::from_str(v["common"]["business_binds"].as_str().unwrap()).unwrap();
    assert_eq!(parsed2, obj);

    // 空对象原样序列化为 {}
    let v = merge_edit_payload("note123", &fixture_original(), &json!({}), &opts, &tags, None).unwrap();
    assert_eq!(v["common"]["business_binds"], "{}");

    // null 与空数组使用默认对象
    for empty in [Value::Null, json!([])] {
        let v = merge_edit_payload("note123", &fixture_original(), &empty, &opts, &tags, None).unwrap();
        let field = v["common"]["business_binds"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(field).unwrap();
        assert!(parsed.is_object(), "空 binds 应使用默认对象: {field}");
        assert_eq!(parsed["version"], 1);
        assert_eq!(parsed["noteId"], 0);
        assert_eq!(parsed["bizType"], 0);
        assert_eq!(parsed["optionRelationList"], json!([]));
        assert_eq!(parsed["noteCollectionBind"]["id"], "");
        assert!(v.get("business_binds").is_none());
    }

    // 非空对象（含嵌套 null 键）原样透传，不报错也不补键
    let nested = json!({"binds": null});
    let v = merge_edit_payload("note123", &fixture_original(), &nested, &opts, &tags, None).unwrap();
    let parsed: Value = serde_json::from_str(v["common"]["business_binds"].as_str().unwrap()).unwrap();
    assert_eq!(parsed, nested);

    // 坏 JSON / 非空标量 / 非空非对象数组必须报错，绝不静默清空
    for garbage in [json!("not-json{"), json!(1), json!(true), json!([1, 2])] {
        let r = merge_edit_payload("note123", &fixture_original(), &garbage, &opts, &tags, None);
        assert!(r.is_err(), "非法 binds 必须报错: {garbage}");
    }
}

#[test]
fn merge_top_level_whitelist_no_stale_fields() {
    let flat = json!({
        "title": "旧标题",
        "desc": "旧正文",
        "privacy": 1,
        "id": "note123",
        "images_list": [{"fileid": "old-f", "width": 10, "height": 20}],
        "hash_tag": [{"name": "保留项"}],
        "post_loc": {"id": "loc-hz", "name": "杭州"},
        "ats": [{"user_id": "u9"}],
        "location": {"name": "杭州"},
        "at_user": [{"user_id": "u9"}]
    });
    let opts = EditOptions {
        title: Some("新标题".to_string()),
        images: vec![PathBuf::from("b.png")],
        ..Default::default()
    };
    let uploaded = [json!({"file_id": "up-1", "width": 100, "height": 100})];
    let out = merge_edit_payload("note123", &flat, &json!([]), &opts, &[], Some(&uploaded)).unwrap();
    assert!(out.get("title").is_none());
    assert!(out.get("desc").is_none());
    assert!(out.get("images_list").is_none());
    assert!(out.get("privacy").is_none());
    assert!(out.get("location").is_none(), "顶层不得输出 location");
    assert!(out.get("at_user").is_none(), "顶层不得输出 at_user");
    assert!(out.get("business_binds").is_none(), "顶层不得输出 business_binds");
    assert_eq!(out["common"]["title"], "新标题");
    assert_eq!(out["common"]["hash_tag"], json!([{"name": "保留项"}]));
    assert!(out["image_info"].is_object(), "image_info 必须是对象");
    assert_eq!(out["image_info"]["images"], json!(uploaded));
    assert_eq!(out["common"]["post_loc"], json!({"id": "loc-hz", "name": "杭州"}));
    assert_eq!(out["common"]["ats"], json!([{"user_id": "u9"}]));
    let mut keys: Vec<_> = out.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["common", "image_info", "video_info"]);
}

#[test]
fn merge_missing_privacy_refuses_guess_without_explicit_flag() {
    let mut orig = fixture_original();
    orig.as_object_mut().unwrap().remove("privacy");
    orig.as_object_mut().unwrap().remove("privacy_info");
    let opts_none = EditOptions { title: Some("新标题".to_string()), ..Default::default() };
    let err = merge_edit_payload("note123", &orig, &fixture_binds(), &opts_none, &[], None).unwrap_err();
    assert!(err.contains("隐私"), "错误应说明隐私缺失: {err}");
    assert!(!err.starts_with("PARAM:"), "隐私缺失是运行期错误，不是 PARAM: {err}");

    let opts_pub = EditOptions { title: Some("新标题".to_string()), privacy: Some(0), ..Default::default() };
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts_pub, &[], None).unwrap();
    assert_eq!(v["common"]["privacy_info"]["type"], 0);
    assert_eq!(v["common"]["privacy_info"]["op_type"], 1);
}

#[test]
fn merge_edit_updates_common_hash_tag_and_desc() {
    let orig = fixture_original();
    let opts = EditOptions { topics: vec!["咖啡".to_string(), "冷门词".to_string()], ..Default::default() };
    let resolved = vec![("t9".to_string(), "咖啡".to_string()), ("".to_string(), "冷门词".to_string())];
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &resolved, None).unwrap();
    let desc = v["common"]["desc"].as_str().unwrap();
    assert!(desc.contains("#咖啡[话题]#"), "desc={desc}");
    assert!(desc.contains("#冷门词#"), "降级词拼普通标签: desc={desc}");
    let ht = v["common"]["hash_tag"].as_array().unwrap();
    assert!(ht.iter().any(|x| x == &json!({"id":"old-t","name":"旧话题","type":"topic"})), "保留旧话题: {ht:?}");
    assert!(ht.iter().any(|x| x == &json!({"id":"t9","name":"咖啡","type":"topic"})), "新话题按实体写入: {ht:?}");
    assert!(!ht.iter().any(|x| x["name"] == "冷门词"), "降级词不得进 hash_tag: {ht:?}");
    assert_eq!(ht.iter().filter(|x| x["id"] == "t9").count(), 1, "按 id 去重");
    let bb = v["common"]["business_binds"].as_str().unwrap();
    assert!(!bb.contains("咖啡"), "话题不得进入 business_binds: {bb}");
}

#[test]
fn merge_algebra_property_random_inputs() {
    // 固定 seed xorshift，≥500 组随机输入验证合并代数不变量
    let mut seed: u64 = 0x9E3779B97F4A7C15;
    let mut next = move || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut ok_count = 0usize;
    for _ in 0..2000 {
        let title_len = 15 + (next() % 11) as usize; // 15..=25
        let desc_len = 980 + (next() % 41) as usize; // 980..=1020
        let n_topics = (next() % 4) as usize;
        let privacy = (next() % 2) as u8;
        let title = "标".repeat(title_len);
        let desc = "文".repeat(desc_len);
        let mut topics = Vec::new();
        let mut resolved = Vec::new();
        for i in 0..n_topics {
            let kw = format!("话{i}");
            topics.push(kw.clone());
            resolved.push((format!("id{i}"), kw));
        }
        let mut orig = fixture_original();
        orig["privacy"] = json!({"type": privacy, "op_type": 1});
        let opts = EditOptions {
            title: Some(title.clone()),
            text: Some(desc.clone()),
            topics,
            ..Default::default()
        };
        let res = merge_edit_payload("note123", &orig, &fixture_binds(), &opts, &resolved, None);
        let title_ok = (1..=20).contains(&title.trim().chars().count());
        // 合并后的正文（原正文 + 话题标签）不得超过 1000 字
        let mut merged_desc = desc.clone();
        for i in 0..n_topics {
            merged_desc.push_str(&format!(" #话{i}[话题]#"));
        }
        let desc_ok = merged_desc.trim().chars().count() <= 1000;
        if !(title_ok && desc_ok) {
            let err = res.expect_err("超长必须 Err");
            assert!(err.starts_with("PARAM:"), "超长错误应以 PARAM: 开头: {err}");
            continue;
        }
        let v = res.expect("合法输入必须 Ok");
        ok_count += 1;
        assert_eq!(v["common"]["note_id"], "note123");
        let imgs = v["image_info"]["images"].as_array().expect("images 数组");
        assert!(!imgs.is_empty());
        for im in imgs {
            assert!(!im["file_id"].as_str().unwrap_or("").is_empty());
            assert!(im.get("fileid").is_none());
        }
        let bb: Value = serde_json::from_str(v["common"]["business_binds"].as_str().unwrap()).unwrap();
        assert!(bb.is_object(), "business_binds 必须为对象 JSON");
        assert_eq!(v["common"]["privacy_info"]["type"], privacy);
    }
    assert!(ok_count > 200, "至少应有足够多合法样本: {ok_count}");
}

#[test]
fn merge_empty_original_desc_only_title_edit_allowed() {
    let mut orig = fixture_original();
    orig["desc"] = json!("");
    let opts_title = EditOptions { title: Some("新标题".to_string()), ..Default::default() };
    let v = merge_edit_payload("note123", &orig, &fixture_binds(), &opts_title, &[], None).unwrap();
    assert_eq!(v["common"]["desc"], "");

    let opts_ws = EditOptions { text: Some("  ".to_string()), ..Default::default() };
    assert!(merge_edit_payload("note123", &orig, &fixture_binds(), &opts_ws, &[], None).is_err());
    let opts_topic = EditOptions { topics: vec!["咖啡".to_string()], ..Default::default() };
    let tags = vec![("t9".to_string(), "咖啡".to_string())];
    let v2 = merge_edit_payload("note123", &orig, &fixture_binds(), &opts_topic, &tags, None).unwrap();
    assert!(v2["common"]["desc"].as_str().unwrap().contains("咖啡"));
}

// ---- fetch_editable_note mock 测试（env 串行锁保护） ----

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard;
impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var("XHS_EDITH_BASE_URL_OVERRIDE");
            std::env::remove_var("XHS_EDIT_STEP_DELAY_MS");
        }
    }
}

fn spawn_router_mock(detail_body: String, bind_body: String) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let paths2 = paths.clone();
    thread::spawn(move || {
        let started = std::time::Instant::now();
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if raw.windows(4).any(|w| w == b"\r\n\r\n") { break; }
                            }
                            Err(_) => break,
                        }
                    }
                    let head = String::from_utf8_lossy(&raw).to_string();
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    paths2.lock().unwrap().push(path.clone());
                    let body = if path.contains("/business_bind") { &bind_body } else { &detail_body };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(), body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    thread::sleep(Duration::from_millis(20));
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if started.elapsed() > Duration::from_secs(15) { break; }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    thread::sleep(Duration::from_millis(30));
    (format!("http://127.0.0.1:{port}"), paths)
}

fn make_session(tag: &str) -> Session {
    let dir = std::env::temp_dir().join(format!(
        "xhs-edit-test-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"test-a1"},{"name":"gid","value":"test-gid"}]}"#,
    ).unwrap();
    // 预写新鲜 ds 缓存，避免 signed_request_params 的 ds_pair() 回源真实
    // https://as.xiaohongshu.com/api/sec/v1/ds（CI 上会超时）。测试全程只打本地 mock。
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::fs::write(
        dir.join("bin").join("ds_cache.json"),
        format!(r#"{{"dsl":"1700000000000","fetched_at_ms":{now_ms},"dsllt":{now_ms}}}"#),
    ).unwrap();
    build_session(Some(dir.to_str().unwrap())).expect("build_session")
}

#[tokio::test]
async fn fetch_editable_note_rejects_mismatched_owner_id() {
    let _lock = ENV_LOCK.lock().await;
    let detail = json!({"code": 0, "success": true, "data": fixture_original()}).to_string();
    let (url, paths) = spawn_router_mock(detail, json!({"code":0,"success":true,"data":[]}).to_string());
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url);
        std::env::set_var("XHS_EDIT_STEP_DELAY_MS", "0");
    }
    let _guard = EnvGuard;
    let mut s = make_session("mismatch");
    let err = fetch_editable_note(&mut s, "other_note_id").await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Business);
    assert!(err.message.contains("非本人笔记或归属不匹配"), "msg={}", err.message);
    assert!(err.message.contains("仅支持修改本人笔记"), "msg={}", err.message);
    assert!(err.message.contains("note123"), "msg 应含原稿归属: {}", err.message);
    let reqs = paths.lock().unwrap();
    assert_eq!(reqs.len(), 1, "归属不符应在 sleep 前立即拒绝，不发 business_bind，实际请求: {reqs:?}");
    assert!(reqs[0].contains("detail"));
}

#[tokio::test]
async fn fetch_editable_note_rejects_incomplete_detail_data() {
    let _lock = ENV_LOCK.lock().await;
    let detail = json!({"code": 0, "success": true, "data": {"title": "无归属", "desc": "x"}}).to_string();
    let (url, paths) = spawn_router_mock(detail, json!({"code":0,"success":true,"data":{}}).to_string());
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url);
        std::env::set_var("XHS_EDIT_STEP_DELAY_MS", "0");
    }
    let _guard = EnvGuard;
    let mut s = make_session("incomplete");
    let err = fetch_editable_note(&mut s, "note123").await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Business);
    assert_eq!(exit_code_of(&err), 1);
    assert!(err.message.contains("原稿数据不完整"), "msg={}", err.message);
    assert!(!err.message.contains("非本人笔记"), "缺归属不应冒充非本人笔记: {}", err.message);
    let reqs = paths.lock().unwrap();
    assert_eq!(reqs.len(), 1, "缺归属应在 sleep 前拒绝: {reqs:?}");
}

#[tokio::test]
async fn fetch_editable_note_returns_unwrapped_data_and_bind_data() {
    let _lock = ENV_LOCK.lock().await;
    let detail = json!({"code": 0, "success": true, "data": fixture_original()}).to_string();
    let bind_inner = fixture_binds();
    let bind = json!({"code": 0, "success": true, "data": bind_inner}).to_string();
    let (url, _) = spawn_router_mock(detail, bind);
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url);
        std::env::set_var("XHS_EDIT_STEP_DELAY_MS", "0");
    }
    let _guard = EnvGuard;
    let mut s = make_session("ok");
    let (d, b) = fetch_editable_note(&mut s, "note123").await.unwrap();
    assert_eq!(d, fixture_original());
    assert_eq!(b, bind_inner);
}

#[tokio::test]
async fn fetch_editable_note_null_bind_data_preserved_as_null() {
    let _lock = ENV_LOCK.lock().await;
    let detail = json!({"code": 0, "success": true, "data": fixture_original()}).to_string();
    let bind = json!({"code": 0, "success": true, "data": Value::Null}).to_string();
    let (url, _) = spawn_router_mock(detail, bind);
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url);
        std::env::set_var("XHS_EDIT_STEP_DELAY_MS", "0");
    }
    let _guard = EnvGuard;
    let mut s = make_session("nullbind");
    let (_, b) = fetch_editable_note(&mut s, "note123").await.unwrap();
    assert_eq!(b, Value::Null, "bind data 保持原样，不在 fetch 里压成数组");
}

#[tokio::test]
async fn fetch_editable_note_wraps_bind_business_err_with_context() {
    let _lock = ENV_LOCK.lock().await;
    let detail = json!({"code": 0, "success": true, "data": fixture_original()}).to_string();
    // bind 返回非风控非登录的业务错误码（注意 classify_response 会先将 code!=0 归为 Business Err）
    let bind = json!({"code": 99999, "success": false, "msg": "绑定服务开小差了"}).to_string();
    let (url, _) = spawn_router_mock(detail, bind);
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &url);
        std::env::set_var("XHS_EDIT_STEP_DELAY_MS", "0");
    }
    let _guard = EnvGuard;
    let mut s = make_session("binderr");
    let e = fetch_editable_note(&mut s, "note123").await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Business);
    assert_ne!(exit_code_of(&e), 3);
    assert_ne!(exit_code_of(&e), 5);
    assert!(e.message.contains("拉取原稿绑定（business_bind）失败："), "msg={}", e.message);
    assert!(e.message.contains("绑定服务开小差了"), "msg={}", e.message);
}


// ---- Task 6: edit / edit-status CLI 子进程 mock 测试 ----

#[derive(Clone, Copy)]
enum PutMode {
    Ok,
    Risk461,
    DropConnection,
    BadJson,
    BadGateway502,
}

struct CliMockCfg {
    detail_id: String,
    put_mode: PutMode,
    ros_status: &'static str,
    /// 原稿 privacy.type；None 表示原稿缺隐私字段。
    detail_privacy: Option<u64>,
    /// 回读时覆盖 privacy.type（模拟平台未生效）。
    readback_privacy: Option<u64>,
    /// 回读时覆盖图片数量（模拟平台未生效）。
    readback_image_count: Option<usize>,
    /// 回读时覆盖 desc（模拟平台折叠换行）。
    readback_desc: Option<String>,
    /// 回读时 data 返回非对象（模拟回读失败）。
    readback_non_object: bool,
    /// 回读时顶层 hash_tag 保留旧值、仅在 data.common.hash_tag 返回提交后的新话题（模拟平台嵌套形态）。
    readback_stale_top_hash_tag: bool,
}

impl Default for CliMockCfg {
    fn default() -> Self {
        Self {
            detail_id: "n123".to_string(),
            put_mode: PutMode::Ok,
            ros_status: "200 OK",
            detail_privacy: Some(0),
            readback_privacy: None,
            readback_image_count: None,
            readback_desc: None,
            readback_non_object: false,
            readback_stale_top_hash_tag: false,
        }
    }
}

struct CliMock {
    base_url: String,
    events: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    put_bodies: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for CliMock {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_cli_mock(cfg: CliMockCfg) -> CliMock {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let put_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let ev2 = events.clone();
    let pb2 = put_bodies.clone();
    let st2 = stop.clone();
    let handle = std::thread::spawn(move || {
        while !st2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let ev = ev2.clone();
                    let pb = pb2.clone();
                    let c_detail_id = cfg.detail_id.clone();
                    let put_mode = cfg.put_mode;
                    let ros_status = cfg.ros_status;
                    let detail_privacy = cfg.detail_privacy;
                    let readback_privacy = cfg.readback_privacy;
                    let readback_image_count = cfg.readback_image_count;
                    let readback_desc = cfg.readback_desc.clone();
                    let readback_non_object = cfg.readback_non_object;
                    let readback_stale_top_hash_tag = cfg.readback_stale_top_hash_tag;
                    std::thread::spawn(move || {
                        use std::net::Shutdown;
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
                        let mut raw: Vec<u8> = Vec::new();
                        let mut buf = [0u8; 4096];
                        let mut content_len = 0usize;
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    raw.extend_from_slice(&buf[..n]);
                                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                        let head = String::from_utf8_lossy(&raw[..pos]).to_string();
                                        for line in head.lines() {
                                            let lower = line.to_ascii_lowercase();
                                            if let Some(v) = lower.strip_prefix("content-length:") {
                                                content_len = v.trim().parse().unwrap_or(0);
                                            }
                                        }
                                        if raw.len() >= pos + 4 + content_len {
                                            break;
                                        }
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let text = String::from_utf8_lossy(&raw).to_string();
                        let mut parts = text.split_whitespace();
                        let method = parts.next().unwrap_or("").to_string();
                        let target = parts.next().unwrap_or("").to_string();
                        let path = target.split('?').next().unwrap_or("");
                        let body_str = raw.windows(4)
                            .position(|w| w == b"\r\n\r\n")
                            .map(|pos| String::from_utf8_lossy(&raw[pos + 4..]).to_string())
                            .unwrap_or_default();

                        let mut event = format!("{method} {path}");
                        let mut status = "200 OK";
                        let body: String;

                        if method == "GET" && path == "/api/sns/web/v2/user/me" {
                            event = "GET user/me".to_string();
                            body = json!({"code":0,"success":true,"data":{"user_id":"me-user-1"}}).to_string();
                        } else if method == "GET" && path.ends_with("/postgw/note/detail") {
                            event = "GET detail".to_string();
                            let last_put = pb.lock().unwrap().last().cloned();
                            if last_put.is_some() && readback_non_object {
                                body = json!({"code":0,"success":true,"data":null}).to_string();
                            } else {
                                let mut data = json!({
                                    "id": c_detail_id,
                                    "type": "normal",
                                    "title": "原标题",
                                    "desc": "原正文 #旧话题[话题]#",
                                    "images_list": [{"fileid": "f1", "width": 800, "height": 600}],
                                    "hash_tag": [{"id": "old-t", "name": "旧话题", "type": "topic"}],
                                    "post_loc": {"id": "loc1", "name": "上海"},
                                    "ats": []
                                });
                                if let Some(t) = detail_privacy {
                                    data["privacy"] = json!({"type": t, "op_type": 1});
                                }
                                if let Some(put_body) = last_put {
                                    let sub: Value = serde_json::from_str(&put_body).unwrap_or(Value::Null);
                                    let common = sub.get("common").cloned().unwrap_or(Value::Null);
                                    if let Some(t) = common.get("title") {
                                        data["title"] = t.clone();
                                    }
                                    if let Some(d) = common.get("desc") {
                                        data["desc"] = d.clone();
                                    }
                                    if let Some(ht) = common.get("hash_tag") {
                                        data["hash_tag"] = ht.clone();
                                        if readback_stale_top_hash_tag {
                                            data["hash_tag"] = json!([{"id": "old-t", "name": "旧话题", "type": "topic"}]);
                                            data["common"] = json!({"hash_tag": ht.clone()});
                                        }
                                    }
                                    let sub_imgs = sub.pointer("/image_info/images").and_then(|a| a.as_array()).cloned().unwrap_or_default();
                                    data["images_list"] = json!(sub_imgs.iter().map(|im| json!({
                                        "fileid": im.get("file_id").and_then(|v| v.as_str()).unwrap_or(""),
                                        "width": im.get("width").cloned().unwrap_or(Value::Null),
                                        "height": im.get("height").cloned().unwrap_or(Value::Null),
                                    })).collect::<Vec<_>>());
                                    if let Some(t) = common.pointer("/privacy_info/type") {
                                        data["privacy"] = json!({"type": t, "op_type": 1});
                                    }
                                    if let Some(t) = readback_privacy {
                                        data["privacy"] = json!({"type": t, "op_type": 1});
                                    }
                                    if let Some(n) = readback_image_count {
                                        data["images_list"] = json!((0..n).map(|i| json!({"fileid": format!("rb{i}")})).collect::<Vec<_>>());
                                    }
                                    if let Some(ref d) = readback_desc {
                                        data["desc"] = json!(d);
                                    }
                                }
                                body = json!({"code":0,"success":true,"data":data}).to_string();
                            }
                        } else if method == "GET" && path.ends_with("/postgw/note/business_bind") {
                            event = "GET bind".to_string();
                            body = json!({"code":0,"success":true,"data":{
                                "version":1,"noteId":0,"noteCollectionBind":{"id":"c1"},
                                "userDeclarationBind":{"origin":2},"optionRelationList":[]
                            }}).to_string();
                        } else if method == "GET" && path.contains("/permit") {
                            event = "GET permit".to_string();
                            body = json!({"code":0,"success":true,"data":{"uploadTempPermits":[{
                                "uploadAddr": "ros-upload.xiaohongshu.com",
                                "fileIds": ["spectrum/newfid1"],
                                "expireTime": "1780000000000",
                                "token": "mock-token"
                            }]}}).to_string();
                        } else if method == "PUT" && path.starts_with("/spectrum/") {
                            event = "PUT ros_image".to_string();
                            status = ros_status;
                            body = "upload failed".to_string();
                        } else if method == "PUT" && path.ends_with("/postgw/note/update") {
                            event = "PUT update".to_string();
                            pb.lock().unwrap().push(body_str);
                            match put_mode {
                                PutMode::Ok => {
                                    body = json!({"code":0,"success":true,"data":{}}).to_string();
                                }
                                PutMode::BadJson => {
                                    status = "200 OK";
                                    body = "<html>not json</html>".to_string();
                                }
                                PutMode::BadGateway502 => {
                                    status = "502 Bad Gateway";
                                    body = "<html>bad gateway</html>".to_string();
                                }
                                PutMode::Risk461 => {
                                    status = "461 Precondition Required";
                                    body = json!({"success":false,"code":300012,"msg":"verify","verify_type":1,"verify_uuid":"u1"}).to_string();
                                }
                                PutMode::DropConnection => {
                                    ev.lock().unwrap().push(event);
                                    let _ = stream.shutdown(Shutdown::Both);
                                    std::thread::sleep(Duration::from_millis(20));
                                    return;
                                }
                            }
                        } else if method == "POST" && path.contains("/search/topic") {
                            event = "POST topic".to_string();
                            body = json!({"code":0,"success":true,"data":{"topic_info_dtos":[{"id":"tid1","name":"穿搭","link":""}]}}).to_string();
                        } else {
                            body = json!({"code":0,"success":true,"data":{}}).to_string();
                        }

                        ev.lock().unwrap().push(event);
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.as_bytes().len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        let _ = stream.shutdown(Shutdown::Both);
                        std::thread::sleep(Duration::from_millis(20));
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    });
    thread::sleep(Duration::from_millis(30));
    CliMock { base_url: format!("http://127.0.0.1:{port}"), events, put_bodies, stop, handle: Some(handle) }
}

fn run_edit_cli(args: &[&str], mock: &CliMock, home_tag: &str) -> (i32, serde_json::Value, String, String) {
    let home = std::env::temp_dir().join(format!(
        "xhs-edit-cli-{}-{home_tag}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(
        home.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"test-a1-value"},{"name":"gid","value":"test-gid"},{"name":"web_session","value":"test-web-session"},{"name":"webBuild","value":"6.32.2"}]}"#,
    ).unwrap();
    // 预写 ds 缓存：CLI 子进程 signed_request_params 会走 ds_pair()，无缓存时会回源真实
    // https://as.xiaohongshu.com/api/sec/v1/ds（CI 上超时）。此 mock 未提供 /ds 路由，故用缓存。
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::fs::write(
        home.join("bin").join("ds_cache.json"),
        format!(r#"{{"dsl":"1700000000000","fetched_at_ms":{now_ms},"dsllt":{now_ms}}}"#),
    ).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_xhs-cli"))
        .args(args)
        .env("XHS_HOME", &home)
        .env("XHS_EDITH_BASE_URL_OVERRIDE", &mock.base_url)
        .env("XHS_ROS_BASE_URL_OVERRIDE", &mock.base_url)
        .env("XHS_EDIT_STEP_DELAY_MS", "0")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let code = out.status.code().unwrap_or(-1);
    let so = String::from_utf8_lossy(&out.stdout).to_string();
    let se = String::from_utf8_lossy(&out.stderr).to_string();
    let v: serde_json::Value = serde_json::from_str(so.trim()).unwrap_or_else(|e| panic!("stdout 非 JSON: {e}; stdout={so}; stderr={se}"));
    (code, v, so, se)
}

fn sample_png_edit(path: &std::path::Path) {
    let png = [
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
        0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
        0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x10,
        0x08, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44,
        0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(path, png).unwrap();
}

fn count_event(events: &[String], name: &str) -> usize {
    events.iter().filter(|e| e.as_str() == name).count()
}

fn pos_of(events: &[String], name: &str) -> Option<usize> {
    events.iter().position(|e| e == name)
}

#[test]
fn edit_dry_run_only_reads_original_and_never_writes_or_permits() {
    let mock = spawn_cli_mock(CliMockCfg::default());
    let (code, v, _, se) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--json"], &mock, "dry1");
    assert_eq!(code, 0, "stderr={se}");
    assert_eq!(v["dry_run"], true, "v={v}");
    assert_eq!(v["after_preview"]["common"]["title"], "新标题");
    assert!(v["after_preview"]["image_info"].is_object(), "image_info 必须是对象: {v}");
    assert_eq!(v["after_preview"]["image_info"]["images"][0]["file_id"], "f1");
    assert!(v["after_preview"].get("location").is_none(), "顶层不得输出 location");
    assert!(v["after_preview"].get("business_binds").is_none(), "顶层不得输出 business_binds");
    let ev = mock.events.lock().unwrap().clone();
    assert!(ev.contains(&"GET user/me".to_string()), "ev={ev:?}");
    assert!(ev.contains(&"GET detail".to_string()), "ev={ev:?}");
    assert!(ev.contains(&"GET bind".to_string()), "ev={ev:?}");
    assert_eq!(count_event(&ev, "GET permit"), 0, "ev={ev:?}");
    assert_eq!(count_event(&ev, "PUT ros_image"), 0, "ev={ev:?}");
    assert_eq!(count_event(&ev, "PUT update"), 0, "ev={ev:?}");
}

#[test]
fn edit_dry_run_unparseable_image_reports_null_dimensions_and_warning() {
    let mock = spawn_cli_mock(CliMockCfg::default());
    let tmp = std::env::temp_dir().join(format!("xhs-edit-badimg-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).ok();
    let bad = tmp.join("bad.png");
    std::fs::write(&bad, b"not an image").unwrap();
    let (code, v, _so, se) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--img", bad.to_str().unwrap(), "--json"], &mock, "dry-img-bad");
    assert_eq!(code, 0, "stderr={se}");
    assert_eq!(v["dry_run"], true, "v={v}");
    let imgs = v["after_preview"]["image_info"]["images"].as_array().expect("images array");
    assert_eq!(imgs[0]["width"], serde_json::Value::Null, "v={v}");
    assert_eq!(imgs[0]["height"], serde_json::Value::Null, "v={v}");
    let warns = v["warnings"].as_array().expect("warnings array");
    assert!(warns.iter().any(|w| w.as_str().unwrap_or("").contains("无法解析尺寸")), "v={v}");
    let _ = std::fs::remove_file(&bad);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn edit_dry_run_rejects_unauthorized_note_id_mismatch() {
    let mock = spawn_cli_mock(CliMockCfg { detail_id: "other-note".to_string(), ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题"], &mock, "dry2");
    assert_eq!(code, 1, "so={so}");
    assert_eq!(v["ok"], false, "v={v}");
    let ev = mock.events.lock().unwrap().clone();
    assert_eq!(count_event(&ev, "PUT update"), 0, "ev={ev:?}");
    assert_eq!(count_event(&ev, "PUT ros_image"), 0, "ev={ev:?}");
}

#[test]
fn edit_yes_executes_exact_sequence_single_put() {
    let mock = spawn_cli_mock(CliMockCfg::default());
    let (code, v, so, se) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes"], &mock, "yes3");
    assert_eq!(code, 0, "so={so} se={se}");
    assert_eq!(v["ok"], true, "v={v}");
    assert!(v["verified"].is_boolean(), "v={v}");
    let ev = mock.events.lock().unwrap().clone();
    assert_eq!(count_event(&ev, "GET permit"), 0, "未传 --img 不得调 permit: {ev:?}");
    assert_eq!(count_event(&ev, "PUT update"), 1, "PUT update 必须恰一次: {ev:?}");
    let p_user = pos_of(&ev, "GET user/me").expect("user/me");
    let p_detail = pos_of(&ev, "GET detail").expect("detail");
    let p_bind = pos_of(&ev, "GET bind").expect("bind");
    let p_update = pos_of(&ev, "PUT update").expect("update");
    assert!(p_user < p_detail && p_detail < p_bind && p_bind < p_update, "顺序错误: {ev:?}");
    let bodies = mock.put_bodies.lock().unwrap().clone();
    let pb: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(pb["common"]["note_id"], "n123");
    assert_eq!(pb["common"]["title"], "新标题");
    assert!(pb["image_info"].is_object(), "PUT image_info 必须是对象: {pb}");
    assert_eq!(pb["image_info"]["images"][0]["file_id"], "f1");
    assert!(pb.get("location").is_none(), "PUT 顶层不得输出 location");
    assert!(pb.get("at_user").is_none(), "PUT 顶层不得输出 at_user");
    assert!(pb.get("business_binds").is_none(), "PUT 顶层不得输出 business_binds");
    let mut keys: Vec<_> = pb.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, vec!["common", "image_info", "video_info"], "PUT 顶层必须恰好 3 键: {pb}");
    let bb: serde_json::Value = serde_json::from_str(pb["common"]["business_binds"].as_str().unwrap()).unwrap();
    assert!(bb.is_object(), "common.business_binds 必须是对象 JSON: {bb}");
    assert_eq!(bb["noteCollectionBind"]["id"], "c1");
    assert_eq!(v["verified"], true, "回读一致应 verified:true: {v}");
    assert_eq!(v["mismatches"], json!([]), "v={v}");
}

#[test]
fn edit_yes_upload_failure_stops_before_put() {
    let mock = spawn_cli_mock(CliMockCfg { ros_status: "500 Internal Server Error", ..Default::default() });
    let png = std::env::temp_dir().join(format!("xhs-edit-upload-fail-{}.png", std::process::id()));
    sample_png_edit(&png);
    let png_str = png.to_str().unwrap();
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--img", png_str, "--yes", "--json"], &mock, "up4");
    assert_ne!(code, 0, "so={so}");
    assert_eq!(v["ok"], false, "v={v}");
    let ev = mock.events.lock().unwrap().clone();
    assert!(ev.contains(&"GET permit".to_string()), "ev={ev:?}");
    assert!(ev.contains(&"PUT ros_image".to_string()), "ev={ev:?}");
    assert_eq!(count_event(&ev, "PUT update"), 0, "上传失败绝不 PUT update: {ev:?}");
}

#[test]
fn edit_yes_put_461_exits_5_no_retry_and_no_readback() {
    let mock = spawn_cli_mock(CliMockCfg { put_mode: PutMode::Risk461, ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes", "--json"], &mock, "r461");
    assert_eq!(code, 5, "so={so}");
    assert_eq!(v["ok"], false, "v={v}");
    let ev = mock.events.lock().unwrap().clone();
    assert_eq!(count_event(&ev, "PUT update"), 1, "461 绝不重试: {ev:?}");
    let p_update = pos_of(&ev, "PUT update").unwrap();
    let after_update: Vec<&String> = ev[p_update + 1..].iter().collect();
    assert!(!after_update.iter().any(|e| e.as_str() == "GET detail"), "PUT 后不得回读: {ev:?}");
}

#[test]
fn edit_yes_uncertain_network_error_never_retries_and_suggests_edit_status() {
    let mock = spawn_cli_mock(CliMockCfg { put_mode: PutMode::DropConnection, ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes", "--json"], &mock, "unc6");
    assert_eq!(code, 1, "so={so}");
    assert_eq!(v["ok"], false, "v={v}");
    assert_eq!(v["uncertain"], true, "v={v}");
    assert!(v["msg"].as_str().unwrap_or("").contains("edit-status"), "msg 应提示 edit-status: {v}");
    assert!(!so.contains("test-a1-value"), "不得泄漏 cookie 值");
    let ev = mock.events.lock().unwrap().clone();
    assert_eq!(count_event(&ev, "PUT update"), 1, "网络不确定绝不重试: {ev:?}");
}

#[test]
fn edit_status_readonly_returns_title() {
    let mock = spawn_cli_mock(CliMockCfg::default());
    let (code, v, so, _) = run_edit_cli(&["edit-status", "n123", "--json"], &mock, "st7");
    assert_eq!(code, 0, "so={so}");
    assert_eq!(v["title"], "原标题", "v={v}");
    assert_eq!(v["image_count"], 1, "v={v}");
    assert_eq!(v["privacy_type"], 0, "v={v}");
    assert_eq!(v["updated_at"], Value::Null, "v={v}");
    let ev = mock.events.lock().unwrap().clone();
    assert_eq!(count_event(&ev, "PUT update"), 0, "ev={ev:?}");
    assert_eq!(count_event(&ev, "PUT ros_image"), 0, "ev={ev:?}");
}

#[test]
fn edit_status_missing_privacy_reports_null_not_zero() {
    let mock = spawn_cli_mock(CliMockCfg { detail_privacy: None, ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit-status", "n123", "--json"], &mock, "st8");
    assert_eq!(code, 0, "so={so}");
    assert_eq!(v["privacy_type"], Value::Null, "原稿缺隐私应输出 null 不默认 0: {v}");
}

#[test]
fn edit_yes_topic_overflow_exits_2_before_any_upload_or_put() {
    let mock = spawn_cli_mock(CliMockCfg::default());
    let png = std::env::temp_dir().join(format!("xhs-edit-topic-overflow-{}.png", std::process::id()));
    sample_png_edit(&png);
    let png_str = png.to_str().unwrap();
    let long_topic = "超".repeat(40);
    let long_text = "字".repeat(980);
    let (code, v, so, _) = run_edit_cli(
        &["edit", "n123", "--text", long_text.as_str(), "--topic", long_topic.as_str(), "--img", png_str, "--yes", "--json"],
        &mock,
        "ovf",
    );
    let _ = std::fs::remove_file(&png);
    assert_eq!(code, 2, "so={so}");
    assert_eq!(v["ok"], false, "v={v}");
    let ev = mock.events.lock().unwrap().clone();
    assert_eq!(count_event(&ev, "PUT ros_image"), 0, "参数错误前置到上传前: {ev:?}");
    assert_eq!(count_event(&ev, "PUT update"), 0, "参数错误绝不 PUT: {ev:?}");
}

#[test]
fn edit_yes_missing_privacy_without_public_flag_exits_1_no_put() {
    let mock = spawn_cli_mock(CliMockCfg { detail_privacy: None, ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes", "--json"], &mock, "nopriv");
    assert_eq!(code, 1, "so={so}");
    assert_eq!(v["ok"], false, "v={v}");
    assert!(v["msg"].as_str().unwrap_or("").contains("隐私"), "v={v}");
    let ev = mock.events.lock().unwrap().clone();
    assert_eq!(count_event(&ev, "PUT update"), 0, "隐私缺失绝不 PUT: {ev:?}");
}

#[test]
fn edit_yes_private_note_edit_title_verified_true() {
    let mock = spawn_cli_mock(CliMockCfg { detail_privacy: Some(1), ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes", "--json"], &mock, "priv1");
    assert_eq!(code, 0, "so={so}");
    assert_eq!(v["verified"], true, "v={v}");
    assert_eq!(v["mismatches"], json!([]), "v={v}");
    assert_eq!(v["readback_summary"]["privacy_type"], 1, "v={v}");
    let bodies = mock.put_bodies.lock().unwrap().clone();
    let pb: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(pb["common"]["privacy_info"]["type"], 1, "未传隐私标志应保留原稿私密: {pb}");
}

#[test]
fn edit_yes_readback_privacy_mismatch_is_unverified_exit_0() {
    let mock = spawn_cli_mock(CliMockCfg { detail_privacy: Some(1), readback_privacy: Some(0), ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes", "--json"], &mock, "rbpriv");
    assert_eq!(code, 0, "so={so}");
    assert_eq!(v["verified"], false, "v={v}");
    let mism = v["mismatches"].as_array().unwrap();
    assert!(mism.iter().any(|m| m == "privacy"), "mismatches={mism:?}");
    assert!(v["msg"].as_str().unwrap_or("").contains("mismatches"), "v={v}");
}

#[test]
fn edit_yes_readback_images_mismatch_is_unverified_exit_0() {
    let mock = spawn_cli_mock(CliMockCfg { readback_image_count: Some(3), ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes", "--json"], &mock, "rbimg");
    assert_eq!(code, 0, "so={so}");
    assert_eq!(v["verified"], false, "v={v}");
    let mism = v["mismatches"].as_array().unwrap();
    assert!(mism.iter().any(|m| m == "images"), "mismatches={mism:?}");
}

#[test]
fn edit_yes_desc_newline_folding_is_not_a_mismatch() {
    let mock = spawn_cli_mock(CliMockCfg { readback_desc: Some("行1\n行2".to_string()), ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--text", "行1\n\n行2", "--yes", "--json"], &mock, "nlfold");
    assert_eq!(code, 0, "so={so}");
    assert_eq!(v["verified"], true, "换行折叠不应判 mismatch: {v}");
    assert_eq!(v["mismatches"], json!([]), "v={v}");
}

#[test]
fn edit_yes_readback_non_object_is_unverified_readback() {
    let mock = spawn_cli_mock(CliMockCfg { readback_non_object: true, ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes", "--json"], &mock, "rbnull");
    assert_eq!(code, 0, "so={so}");
    assert_eq!(v["verified"], false, "v={v}");
    assert_eq!(v["mismatches"], json!(["readback"]), "v={v}");
    assert_eq!(v["readback_summary"], Value::Null, "v={v}");
}

#[test]
fn edit_yes_readback_reads_common_hash_tag_before_stale_top_level() {
    let mock = spawn_cli_mock(CliMockCfg { readback_stale_top_hash_tag: true, ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--topic", "穿搭", "--yes", "--json"], &mock, "rbcommon");
    assert_eq!(code, 0, "so={so}");
    assert_eq!(v["verified"], true, "回读应优先读 common.hash_tag，不得因顶层旧 hash_tag 误报: {v}");
    assert_eq!(v["mismatches"], json!([]), "v={v}");
}

#[test]
fn edit_yes_topic_parsed_into_hash_tag_and_verified() {
    let mock = spawn_cli_mock(CliMockCfg::default());
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--topic", "穿搭", "--yes", "--json"], &mock, "topicok");
    assert_eq!(code, 0, "so={so}");
    assert_eq!(v["verified"], true, "v={v}");
    assert_eq!(v["mismatches"], json!([]), "v={v}");
    let bodies = mock.put_bodies.lock().unwrap().clone();
    let pb: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(pb["common"]["hash_tag"], json!([
        {"id": "old-t", "name": "旧话题", "type": "topic"},
        {"id": "tid1", "name": "穿搭", "type": "topic"}
    ]), "pb={pb}");
    assert!(pb["common"]["desc"].as_str().unwrap().contains("#穿搭[话题]#"), "pb={pb}");
    let bb = pb["common"]["business_binds"].as_str().unwrap();
    assert!(!bb.contains("穿搭"), "话题不得进入 business_binds: {bb}");
}

#[test]
fn edit_cli_rejects_conflicting_privacy_and_empty_opts_with_exit_2() {
    let mock = spawn_cli_mock(CliMockCfg::default());
    let (code1, v1, _, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--private", "--public"], &mock, "conf1");
    assert_eq!(code1, 2);
    assert_eq!(v1["ok"], false);
    let (code2, v2, _, _) = run_edit_cli(&["edit", "n123", "--yes"], &mock, "conf2");
    assert_eq!(code2, 2);
    assert_eq!(v2["ok"], false);
    let (code3, v3, _, _) = run_edit_cli(&["edit", "n123", "--title", "--text", "x"], &mock, "conf3");
    assert_eq!(code3, 2);
    assert_eq!(v3["ok"], false);
    let ev = mock.events.lock().unwrap().clone();
    assert!(ev.is_empty(), "本地参数错误不得发任何网络请求: {ev:?}");
}

#[test]
fn edit_yes_bad_json_response_is_uncertain_no_retry() {
    let mock = spawn_cli_mock(CliMockCfg { put_mode: PutMode::BadJson, ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes", "--json"], &mock, "bj");
    assert_eq!(code, 1, "so={so}");
    assert_eq!(v["ok"], false, "v={v}");
    assert_eq!(v["uncertain"], true, "v={v}");
    assert!(v["msg"].as_str().unwrap_or("").contains("edit-status"), "msg 应提示 edit-status: {v}");
    let ev = mock.events.lock().unwrap().clone();
    assert_eq!(count_event(&ev, "PUT update"), 1, "BadJson 绝不重试 PUT: {ev:?}");
}

#[test]
fn edit_yes_http_502_is_uncertain_no_retry() {
    let mock = spawn_cli_mock(CliMockCfg { put_mode: PutMode::BadGateway502, ..Default::default() });
    let (code, v, so, _) = run_edit_cli(&["edit", "n123", "--title", "新标题", "--yes", "--json"], &mock, "bg502");
    assert_eq!(code, 1, "so={so}");
    assert_eq!(v["ok"], false, "v={v}");
    assert_eq!(v["uncertain"], true, "v={v}");
    assert!(v["msg"].as_str().unwrap_or("").contains("edit-status"), "msg 应提示 edit-status: {v}");
    let ev = mock.events.lock().unwrap().clone();
    assert_eq!(count_event(&ev, "PUT update"), 1, "502 绝不重试 PUT: {ev:?}");
}
