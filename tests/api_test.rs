use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use xhs_cli::api::feed::extract_image_hd_url;
use xhs_cli::api::search::parse_search_has_more;
use xhs_cli::api::{
    Comment, SubComment, get_comments_typed, int_to_base36, map_comments, map_note,
    map_search_items, num, num_str, parse_note_url, urlencode, uuid_v4,
};
use xhs_cli::session::{Session, build_session};

#[test]
fn num_extracts_digits_like_bridge() {
    assert_eq!(num(&serde_json::json!("85")), 85);
    assert_eq!(num(&serde_json::json!("1.2万")), 12000);
    assert_eq!(num(&serde_json::json!("3,456")), 3456);
    assert_eq!(num(&serde_json::json!(85)), 85);
    assert_eq!(num(&serde_json::json!(null)), 0);
    assert_eq!(num(&serde_json::json!("")), 0);
    assert_eq!(num(&serde_json::json!("abc")), 0);
}

#[test]
fn num_supports_chinese_and_latin_units_decimals_and_saturation() {
    assert_eq!(num(&serde_json::json!("1.2万")), 12000);
    assert_eq!(num(&serde_json::json!("3.5w")), 35000);
    assert_eq!(num(&serde_json::json!("2K")), 2000);
    assert_eq!(num(&serde_json::json!("3千")), 3000);
    assert_eq!(num(&serde_json::json!("2k")), 2000);
    assert_eq!(num(&serde_json::json!("1.5W")), 15000);
    assert_eq!(num(&serde_json::json!("2,345")), 2345);
    assert_eq!(num(&serde_json::json!("1,200+")), 1200);
    assert_eq!(num(&serde_json::json!(" 456 ")), 456);
    assert_eq!(num(&serde_json::json!("999")), 999);
    assert_eq!(num(&serde_json::json!(1.5)), 2);
    assert_eq!(num(&serde_json::json!("1.5")), 2);
    assert_eq!(num(&serde_json::json!("1.4")), 1);
    assert_eq!(num(&serde_json::json!("abc")), 0);
    assert_eq!(num(&serde_json::json!("")), 0);
    assert_eq!(num(&serde_json::json!(null)), 0);
    assert_eq!(num(&serde_json::json!("-5")), 0);
    assert_eq!(num(&serde_json::json!("-1万")), 0);
    assert_eq!(num(&serde_json::json!("999999999999999999999万")), i64::MAX);
    assert_eq!(num(&serde_json::json!("99999999999999999999")), i64::MAX);
    assert_eq!(num(&serde_json::json!("1.0e30")), i64::MAX);
    assert_eq!(num(&serde_json::json!("1e30")), i64::MAX);
    assert_eq!(num(&serde_json::json!("-0.4")), 0);
    assert_eq!(num(&serde_json::json!("inf万")), i64::MAX);
}

#[test]
fn map_search_items_two_rows() {
    let raw = r#"{
        "success": true,
        "code": 0,
        "data": {
            "has_more": true,
            "items": [
                {
                    "id": "note1",
                    "xsec_token": "tok1",
                    "note_card": {
                        "type": "normal",
                        "display_title": "  标题一  ",
                        "user": {"nickname": "作者甲"},
                        "interact_info": {
                            "liked_count": "1.2万",
                            "collected_count": "345",
                            "comment_count": "12"
                        },
                        "image_list": [{"url": "a"}, {"url": "b"}, {"url": "c"}]
                    }
                },
                {
                    "id": "note2",
                    "xsec_token": "tok2",
                    "note_card": {
                        "type": "video",
                        "display_title": "标题二",
                        "user": {"nickname": "作者乙"},
                        "interact_info": {
                            "liked_count": "85",
                            "collected_count": "7",
                            "comment_count": "0"
                        },
                        "image_list": []
                    }
                }
            ]
        }
    }"#;
    let v: serde_json::Value = serde_json::from_str(raw).unwrap();
    let rows = map_search_items(&v);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, "note1");
    assert_eq!(rows[0].share, "tok1");
    assert_eq!(rows[0].title, "标题一");
    assert_eq!(rows[0].user, "作者甲");
    assert_eq!(rows[0].r#type, "normal");
    assert_eq!(rows[0].liked, 12000);
    assert_eq!(rows[0].collected, 345);
    assert_eq!(rows[0].comments, 12);
    assert_eq!(rows[0].images, 3);
    assert_eq!(rows[1].id, "note2");
    assert_eq!(rows[1].share, "tok2");
    assert_eq!(rows[1].title, "标题二");
    assert_eq!(rows[1].user, "作者乙");
    assert_eq!(rows[1].r#type, "video");
    assert_eq!(rows[1].liked, 85);
    assert_eq!(rows[1].collected, 7);
    assert_eq!(rows[1].comments, 0);
    assert_eq!(rows[1].images, 0);

    // 键序与 xhs-bridge.py 输出一致。
    let s = serde_json::to_string(&rows[0]).unwrap();
    assert_eq!(
        s,
        r#"{"id":"note1","share":"tok1","title":"标题一","user":"作者甲","type":"normal","liked":12000,"collected":345,"comments":12,"images":3}"#
    );
}

#[test]
fn search_row_default_leaves_original_nine_fields_empty() {
    let r = xhs_cli::api::SearchRow::default();
    assert_eq!(r.id, "");
    assert_eq!(r.share, "");
    assert_eq!(r.title, "");
    assert_eq!(r.user, "");
    assert_eq!(r.r#type, "");
    assert_eq!(r.liked, 0);
    assert_eq!(r.collected, 0);
    assert_eq!(r.comments, 0);
    assert_eq!(r.images, 0);
    assert_eq!(r.user_id, "");
    assert_eq!(r.author_token, "");
    assert_eq!(r.shared, 0);
    assert_eq!(r.desc, "");
    assert_eq!(r.publish_time, 0);
    assert_eq!(r.publish_time_text, "");
    assert_eq!(r.cover, "");
    assert_eq!(r.source_keyword, "");
    let s = serde_json::to_string(&r).unwrap();
    assert_eq!(
        s,
        r#"{"id":"","share":"","title":"","user":"","type":"","liked":0,"collected":0,"comments":0,"images":0}"#
    );
}

#[test]
fn map_search_items_maps_extended_eight_fields() {
    let v = serde_json::json!({
        "data": {
            "items": [
                {
                    "id": "n1",
                    "xsec_token": "tok1",
                    "note_card": {
                        "display_title": "标题",
                        "type": "normal",
                        "desc": "摘要正文",
                        "time": 1700000000,
                        "user": {"nickname": "作者", "user_id": "u-123", "xsec_token": "utok-123"},
                        "interact_info": {"liked_count": "10", "shared_count": "42"},
                        "image_list": [{"url_default": "https://img.example/1.jpg"}]
                    }
                },
                {
                    "id": "n2",
                    "xsec_token": "tok2",
                    "note_card": {
                        "display_title": "标题2",
                        "time": 1700000000123_i64,
                        "time_text": "2023-11-14",
                        "user": {"user_id": "u-2"},
                        "interact_info": {"shared_count": 7},
                        "cover": {"url_default": "http://img.example/cover.jpg"}
                    }
                }
            ]
        }
    });
    let rows = map_search_items(&v);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].user_id, "u-123");
    assert_eq!(rows[0].author_token, "utok-123");
    assert_eq!(rows[0].shared, 42);
    assert_eq!(rows[0].desc, "摘要正文");
    assert_eq!(rows[0].publish_time, 1_700_000_000_000);
    assert!(!rows[0].publish_time_text.is_empty(), "缺失 time_text 时须按 publish_time 格式化");
    assert_eq!(rows[0].cover, "https://img.example/1.jpg");
    assert_eq!(rows[0].source_keyword, "", "map_search_items 不臆造来源关键词，由调用方填");
    assert_eq!(rows[1].publish_time, 1_700_000_000_123);
    assert_eq!(rows[1].publish_time_text, "2023-11-14");
    assert_eq!(rows[1].cover, "https://img.example/cover.jpg");
    assert_eq!(rows[1].shared, 7);
}

#[test]
fn search_row_empty_extended_fields_keep_legacy_nine_key_json() {
    let row = xhs_cli::api::SearchRow {
        id: "abc".to_string(),
        share: "tk".to_string(),
        title: "T".to_string(),
        user: "U".to_string(),
        r#type: "normal".to_string(),
        liked: 1,
        collected: 2,
        comments: 3,
        images: 4,
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_string(&row).unwrap(),
        r#"{"id":"abc","share":"tk","title":"T","user":"U","type":"normal","liked":1,"collected":2,"comments":3,"images":4}"#
    );
}

#[test]
fn map_search_items_missing_fields_default() {
    let v = serde_json::json!({
        "success": true,
        "data": {"items": [{"id": "note3"}]}
    });
    let rows = map_search_items(&v);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "note3");
    assert_eq!(rows[0].share, "");
    assert_eq!(rows[0].title, "");
    assert_eq!(rows[0].user, "");
    assert_eq!(rows[0].r#type, "");
    assert_eq!(rows[0].liked, 0);
    assert_eq!(rows[0].collected, 0);
    assert_eq!(rows[0].comments, 0);
    assert_eq!(rows[0].images, 0);
    assert!(map_search_items(&serde_json::json!({"success": true, "data": {}})).is_empty());
}

#[test]
fn map_note_with_empty_image_list() {
    let raw = r#"{
        "success": true,
        "data": {
            "items": [
                {
                    "id": "note1",
                    "note_card": {
                        "title": " 详情标题 ",
                        "desc": " 描述 ",
                        "type": "normal",
                        "user": {"nickname": "作者甲"},
                        "ip_location": "广东",
                        "interact_info": {
                            "liked_count": "100",
                            "collected_count": "20",
                            "comment_count": "3"
                        },
                        "image_list": []
                    }
                }
            ]
        }
    }"#;
    let v: serde_json::Value = serde_json::from_str(raw).unwrap();
    let note = map_note(&v).expect("note");
    assert_eq!(note.title, "详情标题");
    assert_eq!(note.desc, "描述");
    assert_eq!(note.user, "作者甲");
    assert_eq!(note.ip, "广东");
    assert_eq!(note.r#type, "normal");
    assert_eq!(note.liked, 100);
    assert_eq!(note.collected, 20);
    assert_eq!(note.comments, 3);
    assert!(note.images.is_empty());
    assert_eq!(
        serde_json::to_string(&note).unwrap(),
        r#"{"title":"详情标题","desc":"描述","user":"作者甲","ip":"广东","type":"normal","liked":100,"collected":20,"comments":3,"images":[]}"#
    );
}

#[test]
fn map_note_image_url_fallbacks_and_empty() {
    let v = serde_json::json!({
        "success": true,
        "data": {"items": [{
            "note_card": {
                "title": "t",
                "image_list": [
                    {"url_default": "u1"},
                    {"urlDefault": "u2"},
                    {"url": "u3"},
                    {"url_default": "", "urlDefault": "", "url": ""},
                    {"url_default": null, "url": "u5"}
                ]
            }
        }]}
    });
    let note = map_note(&v).expect("note");
    assert_eq!(note.images, vec!["u1", "u2", "u3", "u5"]);
    // 加 image_hd_urls 后 note.images 提取逻辑一字未改（§29.1 硬红线）。
    assert!(
        note.image_hd_urls.is_empty(),
        "无 info_list 时不得产出高清候选"
    );
    // 空 card / 无 items → None
    assert!(map_note(&serde_json::json!({"data": {"items": []}})).is_none());
    assert!(map_note(&serde_json::json!({"data": {"items": [{}]}})).is_none());
    assert!(map_note(&serde_json::json!({"data": {}})).is_none());
}

#[test]
fn map_note_tags_falls_back_to_hash_tag_when_tag_list_empty() {
    let v = serde_json::json!({
        "success": true,
        "data": {"items": [{
            "note_card": {
                "title": "t",
                "tag_list": [],
                "hash_tag": [{"name": "a"}, {"name": "b"}]
            }
        }]}
    });
    let note = map_note(&v).expect("note");
    assert_eq!(note.tags, vec!["a", "b"]);
}

#[test]
fn map_note_tags_prefers_tag_list_and_filters_empty_names() {
    let v = serde_json::json!({
        "success": true,
        "data": {"items": [{
            "note_card": {
                "title": "t",
                "tag_list": [{"name": "t1"}, {"name": ""}, {"name": null}, {}, {"name": "t2"}],
                "hash_tag": [{"name": "h"}]
            }
        }]}
    });
    let note = map_note(&v).expect("note");
    assert_eq!(note.tags, vec!["t1", "t2"]);
}

#[test]
fn map_note_tags_only_empty_names_in_tag_list_falls_back_to_hash_tag() {
    let v = serde_json::json!({
        "success": true,
        "data": {"items": [{
            "note_card": {
                "title": "t",
                "tag_list": [{"name": ""}, {}],
                "hash_tag": [{"name": "h1"}, {"name": ""}, {"name": "h2"}]
            }
        }]}
    });
    let note = map_note(&v).expect("note");
    assert_eq!(note.tags, vec!["h1", "h2"]);
}

#[test]
fn map_note_tags_empty_when_both_absent_or_empty() {
    let v = serde_json::json!({"data": {"items": [{"note_card": {"title": "t", "tag_list": [], "hash_tag": []}}]}});
    let note = map_note(&v).expect("note");
    assert!(note.tags.is_empty());
    let v2 = serde_json::json!({"data": {"items": [{"note_card": {"title": "t"}}]}});
    let note2 = map_note(&v2).expect("note");
    assert!(note2.tags.is_empty());
    // 仅 hash_tag 有值
    let v3 = serde_json::json!({"data": {"items": [{"note_card": {"title": "t", "hash_tag": [{"name": "h"}]}}]}});
    let note3 = map_note(&v3).expect("note");
    assert_eq!(note3.tags, vec!["h"]);
}

// Task 8 Step 3: map_note tags 组合属性测试（固定 seed xorshift，≥500 组）
#[test]
fn map_note_tags_combination_property() {
    let mut state: u64 = 0x0BAD_5EED_1234_9876;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    fn make_tags(shape: u64, next: &mut impl FnMut() -> u64) -> serde_json::Value {
        match shape % 5 {
            0 => serde_json::Value::Null,
            1 => serde_json::json!([]),
            2 => serde_json::json!([{"name": ""}, {}]),
            3 => {
                let n = (next() % 3 + 1) as usize;
                serde_json::Value::Array(
                    (0..n)
                        .map(|i| serde_json::json!({"name": format!("t{i}")}))
                        .collect(),
                )
            }
            _ => {
                let n = (next() % 3 + 1) as usize;
                let mut arr = vec![serde_json::json!({"name": ""})];
                for i in 0..n {
                    arr.push(serde_json::json!({"name": format!("h{i}")}));
                }
                serde_json::Value::Array(arr)
            }
        }
    }
    for iter in 0..600 {
        let tl_shape = next() % 5;
        let ht_shape = next() % 5;
        let tag_list = make_tags(tl_shape, &mut next);
        let hash_tag = make_tags(ht_shape, &mut next);
        let mut card = serde_json::Map::new();
        card.insert("title".into(), serde_json::json!("t"));
        if !tag_list.is_null() {
            card.insert("tag_list".into(), tag_list.clone());
        }
        if !hash_tag.is_null() {
            card.insert("hash_tag".into(), hash_tag.clone());
        }
        let v = serde_json::json!({"success": true, "data": {"items": [{"note_card": card}]}});
        let note = map_note(&v).unwrap_or_else(|| panic!("iter={iter} map_note 应成功"));
        let names = |x: &serde_json::Value| -> Vec<String> {
            x.as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|it| it.get("name").and_then(|n| n.as_str()))
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let from_tl = names(&tag_list);
        let from_ht = names(&hash_tag);
        let expected = if !from_tl.is_empty() {
            from_tl
        } else {
            from_ht
        };
        assert_eq!(
            note.tags, expected,
            "iter={iter} tag_list={tag_list} hash_tag={hash_tag}"
        );
    }
}

#[test]
fn map_comments_sorted_desc_stable_with_subs() {
    let raw = r#"{
        "success": true,
        "data": {
            "comments": [
                {
                    "id": "c1",
                    "content": " 第一条评论 ",
                    "like_count": "5",
                    "ip_location": "北京",
                    "user_info": {"nickname": "用户A"},
                    "sub_comments": [
                        {"content": " 子评论一 ", "like_count": "2", "user_info": {"nickname": "用户A1"}},
                        {"content": "子评论二", "like_count": "1.2万", "user_info": {"nickname": "用户A2"}}
                    ]
                },
                {
                    "id": "c2",
                    "content": "高赞评论",
                    "like_count": "1.2万",
                    "ip_location": "上海",
                    "user_info": {"nickname": "用户B"},
                    "sub_comments": []
                },
                {
                    "id": "c3",
                    "content": "并列评论",
                    "like_count": "12",
                    "ip_location": "浙江",
                    "user_info": {"nickname": "用户C"}
                }
            ]
        }
    }"#;
    let v: serde_json::Value = serde_json::from_str(raw).unwrap();
    let comments = map_comments(&v);
    assert_eq!(comments.len(), 3);
    // likes 降序：12000、12、5；同 likes 保持原顺序（稳定排序）。
    assert_eq!(comments[0].content, "高赞评论");
    assert_eq!(comments[0].likes, 12000);
    assert_eq!(comments[0].ip, "上海");
    assert_eq!(comments[0].user, "用户B");
    assert!(comments[0].sub.is_empty());
    assert_eq!(comments[1].content, "并列评论");
    assert_eq!(comments[1].likes, 12);
    assert_eq!(comments[1].ip, "浙江");
    assert_eq!(comments[1].user, "用户C");
    assert!(comments[1].sub.is_empty());
    assert_eq!(comments[2].content, "第一条评论");
    assert_eq!(comments[2].likes, 5);
    assert_eq!(comments[2].ip, "北京");
    assert_eq!(comments[2].user, "用户A");
    assert_eq!(comments[2].sub.len(), 2);
    assert_eq!(comments[2].sub[0].content, "子评论一");
    assert_eq!(comments[2].sub[0].likes, 2);
    assert_eq!(comments[2].sub[0].user, "用户A1");
    assert_eq!(comments[2].sub[1].content, "子评论二");
    assert_eq!(comments[2].sub[1].likes, 12000);
    assert_eq!(comments[2].sub[1].user, "用户A2");
    assert_eq!(
        serde_json::to_string(&comments[0]).unwrap(),
        r#"{"content":"高赞评论","likes":12000,"ip":"上海","user":"用户B","sub":[],"id":"c2"}"#
    );
    assert_eq!(
        serde_json::to_string(&comments[2].sub[0]).unwrap(),
        r#"{"content":"子评论一","likes":2,"user":"用户A1"}"#
    );
}

#[test]
fn parse_note_url_variants() {
    let u = parse_note_url("https://www.xiaohongshu.com/explore/abc123?xsec_token=tk");
    assert_eq!(u.note_id, "abc123");
    assert_eq!(u.xsec_token, "tk");
    assert_eq!(u.xsec_source, "pc_search");

    let u = parse_note_url(
        "https://www.xiaohongshu.com/explore/abc123?xsec_token=tk&xsec_source=pc_feed",
    );
    assert_eq!(u.note_id, "abc123");
    assert_eq!(u.xsec_token, "tk");
    assert_eq!(u.xsec_source, "pc_feed");

    let u = parse_note_url("https://www.xiaohongshu.com/explore/abc123");
    assert_eq!(u.note_id, "abc123");
    assert_eq!(u.xsec_token, "");
    assert_eq!(u.xsec_source, "pc_search");

    let u = parse_note_url("https://www.xiaohongshu.com/explore/abc123/?xsec_token=tk");
    assert_eq!(u.note_id, "abc123");
    assert_eq!(u.xsec_token, "tk");

    let u = parse_note_url(
        "https://www.xiaohongshu.com/discovery/item/xyz?xsec_source=pc_search&xsec_token=a%3Db",
    );
    assert_eq!(u.note_id, "xyz");
    assert_eq!(u.xsec_token, "a=b");
}

#[test]
fn parse_note_url_strips_trailing_cjk_and_punctuation_without_space() {
    let id = "68a1b2c3d4e5f60718293a4b";
    for tail in ["，快来看看", "快来看看", "。推荐！"] {
        let u1 = parse_note_url(&format!("https://www.xiaohongshu.com/explore/{id}{tail}"));
        assert_eq!(u1.note_id, id, "无 query 尾缀 {tail} 不得混入 note_id");
        let u2 = parse_note_url(&format!("https://www.xiaohongshu.com/explore/{id}?xsec_token=ABCtok123&xsec_source=pc_search{tail}"));
        assert_eq!(u2.note_id, id);
        assert_eq!(u2.xsec_token, "ABCtok123", "token 尾缀 {tail} 不得污染 xsec_token");
        assert_eq!(u2.xsec_source, "pc_search", "source 尾缀 {tail} 不得污染 xsec_source");
    }
}

#[test]
fn int_to_base36_values() {
    assert_eq!(int_to_base36(0), "0");
    assert_eq!(int_to_base36(35), "z");
    assert_eq!(int_to_base36(36), "10");
    assert_eq!(int_to_base36(1295), "zz");
    assert_eq!(int_to_base36(1296), "100");
}

#[test]
fn urlencode_keeps_empty_values_and_doseq_order() {
    let q = urlencode(&[
        ("note_id", "abc"),
        ("cursor", ""),
        ("top_comment_id", ""),
        ("image_formats", "jpg,webp,avif"),
        ("xsec_token", "tk="),
    ]);
    assert_eq!(
        q,
        "note_id=abc&cursor=&top_comment_id=&image_formats=jpg%2Cwebp%2Cavif&xsec_token=tk%3D"
    );
}

#[test]
fn uuid_v4_shape() {
    let u = uuid_v4();
    assert_eq!(u.len(), 36);
    let b = u.as_bytes();
    assert_eq!(b[8], b'-');
    assert_eq!(b[13], b'-');
    assert_eq!(b[18], b'-');
    assert_eq!(b[23], b'-');
    assert_eq!(b[14], b'4');
    assert!(matches!(b[19], b'8' | b'9' | b'a' | b'b'));
}

#[test]
fn num_str_matches_num_semantics_for_string_inputs() {
    assert_eq!(num_str("5千"), 5000);
    assert_eq!(num_str("1.2万"), 12000);
    assert_eq!(num_str("2,345"), 2345);
    assert_eq!(num_str("abc"), 0);
    assert_eq!(num_str(""), 0);
    assert_eq!(num_str("99999999999999999999"), i64::MAX);
}

#[test]
fn comment_maps_id_user_id_create_time_and_is_top() {
    let v = serde_json::json!({
        "data": {"comments": [{
            "id": "c1",
            "content": "正文",
            "like_count": 3,
            "ip_location": "北京",
            "user_info": {"nickname": "用户A", "user_id": "u1"},
            "create_time": 1_718_000_000,
            "top": true,
            "sub_comments": []
        }]}
    });
    let comments = map_comments(&v);
    assert_eq!(comments.len(), 1);
    let c = &comments[0];
    assert_eq!(c.id, "c1", "id 取一级评论 id");
    assert_eq!(c.user_id, "u1", "user_id 取 user_info.user_id");
    assert_eq!(c.create_time_ms, 1_718_000_000_000, "秒应归一为毫秒");
    assert!(c.is_top, "top=true 应判为置顶");
    assert_eq!(
        serde_json::to_string(c).unwrap(),
        r#"{"content":"正文","likes":3,"ip":"北京","user":"用户A","sub":[],"id":"c1","user_id":"u1","create_time_ms":1718000000000,"is_top":true}"#,
        "新字段追加在尾部且键序固定"
    );
}



#[test]
fn comment_extract_images_priority_camelcase_and_normalization() {
    use xhs_cli::api::comment::extract_comment_image_urls;
    // images 非空时优先于 pictures，http:// 归一为 https://，去重且跳过非法元素
    let v = serde_json::json!({
        "images": ["http://sns-img.example.com/a.jpg", "https://sns-img.example.com/a.jpg", "ftp://bad/x", "", 42, null, "  https://sns-img.example.com/b.jpg  "],
        "pictures": ["https://sns-img.example.com/ignored.jpg"]
    });
    assert_eq!(
        extract_comment_image_urls(&v),
        vec![
            "https://sns-img.example.com/a.jpg".to_string(),
            "https://sns-img.example.com/b.jpg".to_string(),
        ]
    );
    // images 为空数组时回退非空 pictures
    let fallback = serde_json::json!({
        "images": [],
        "pictures": ["http://sns-img.example.com/p1.webp"]
    });
    assert_eq!(
        extract_comment_image_urls(&fallback),
        vec!["https://sns-img.example.com/p1.webp".to_string()]
    );
    // 两者均空或缺失 → 空 Vec
    assert!(extract_comment_image_urls(&serde_json::json!({"images": [], "pictures": []})).is_empty());
    assert!(extract_comment_image_urls(&serde_json::json!({})).is_empty());
}

#[test]
fn comment_extract_images_info_list_scene_priority_and_camel_keys() {
    use xhs_cli::api::comment::extract_comment_image_urls;
    // info_list 中 WB_DFT 优先于 WB_PRV 与数组顺序
    let v = serde_json::json!({
        "images": [{
            "info_list": [
                {"image_scene": "WB_PRV", "url": "http://img.example.com/prv.jpg"},
                {"image_scene": "WB_DFT", "url": "http://img.example.com/dft.jpg"}
            ],
            "url": "http://img.example.com/fallback.jpg"
        }]
    });
    assert_eq!(
        extract_comment_image_urls(&v),
        vec!["https://img.example.com/dft.jpg".to_string()]
    );
    // WB_DFT url 非法时继续 WB_PRV，再不行取首个有效 url
    let v2 = serde_json::json!({
        "images": [{
            "info_list": [
                {"image_scene": "WB_PRV", "url": "https://img.example.com/prv2.jpg"},
                {"image_scene": "WB_DFT", "url": "not-a-url"}
            ]
        }]
    });
    assert_eq!(
        extract_comment_image_urls(&v2),
        vec!["https://img.example.com/prv2.jpg".to_string()]
    );
    // 驼峰 infoList / imageScene / urlDefault 兼容，以及回退字段优先级 urlDefault > url
    let camel = serde_json::json!({
        "pictures": [
            {
                "infoList": [
                    {"imageScene": "WB_PRV", "url": "https://img.example.com/cprv.jpg"},
                    {"imageScene": "WB_DFT", "url": "https://img.example.com/cdft.jpg"}
                ],
                "urlDefault": "https://img.example.com/should-not-win.jpg"
            },
            {"urlDefault": "http://img.example.com/ud.jpg", "url": "http://img.example.com/u.jpg"},
            {"urlPre": "http://img.example.com/up.jpg"},
            {"url": ""}
        ]
    });
    assert_eq!(
        extract_comment_image_urls(&camel),
        vec![
            "https://img.example.com/cdft.jpg".to_string(),
            "https://img.example.com/ud.jpg".to_string(),
            "https://img.example.com/up.jpg".to_string(),
        ]
    );
}

#[test]
fn map_comments_populates_images_and_skips_empty_key_on_serialize() {
    let raw = serde_json::json!({
        "data": {
            "comments": [
                {
                    "id": "c1",
                    "content": "带图评论",
                    "like_count": 2,
                    "user_info": {"nickname": "甲"},
                    "images": [{"url_default": "http://sns-img.example.com/c1.jpg"}],
                    "sub_comments": [
                        {"content": "子带图", "like_count": 1, "user_info": {"nickname": "乙"}, "images": ["https://sns-img.example.com/s1.jpg"]},
                        {"content": "子无图", "like_count": 0, "user_info": {"nickname": "丙"}}
                    ]
                },
                {"id": "c2", "content": "无图", "like_count": 0, "user_info": {"nickname": "丁"}}
            ]
        }
    });
    let comments = map_comments(&raw);
    assert_eq!(comments[0].images, vec!["https://sns-img.example.com/c1.jpg".to_string()]);
    assert_eq!(comments[0].sub[0].images, vec!["https://sns-img.example.com/s1.jpg".to_string()]);
    assert!(comments[0].sub[1].images.is_empty());
    assert!(comments[1].images.is_empty());
    let s0 = serde_json::to_string(&comments[0]).unwrap();
    assert!(s0.contains(r#""images":["https://sns-img.example.com/c1.jpg"]"#), "{s0}");
    assert!(s0.contains(r#""images":["https://sns-img.example.com/s1.jpg"]"#), "{s0}");
    let s1 = serde_json::to_string(&comments[1]).unwrap();
    assert!(!s1.contains("images"), "无图时序列化不得出现 images 键: {s1}");
}

fn one_comment(extra: serde_json::Value) -> Comment {
    let mut row = serde_json::json!({"id": "c1", "content": "正文", "like_count": 1});
    if let Some(obj) = row.as_object_mut() {
        if let Some(extra_obj) = extra.as_object() {
            for (k, v) in extra_obj {
                obj.insert(k.clone(), v.clone());
            }
        }
    }
    let v = serde_json::json!({"data": {"comments": [row]}});
    map_comments(&v).remove(0)
}

#[test]
fn comment_create_time_ms_normalizes_seconds_millis_and_invalid() {
    let cases: [(serde_json::Value, i64); 9] = [
        (serde_json::json!(1_718_000_000_i64), 1_718_000_000_000),
        (serde_json::json!(1_718_000_000_123_i64), 1_718_000_000_123),
        (serde_json::json!(100_000_000_000_i64), 100_000_000_000),
        (serde_json::json!(99_999_999_999_i64), 99_999_999_999_000),
        (serde_json::json!(1_000_000_000_i64), 1_000_000_000_000),
        (serde_json::json!(999_999_999_i64), 0),
        (serde_json::json!(0), 0),
        (serde_json::json!(-5), 0),
        (serde_json::json!("1718000000"), 1_718_000_000_000),
    ];
    for (raw, want) in cases {
        let c = one_comment(serde_json::json!({"create_time": raw.clone()}));
        assert_eq!(c.create_time_ms, want, "create_time={raw} 归一化");
    }
    let fallback = one_comment(serde_json::json!({"time": 1_718_000_000}));
    assert_eq!(
        fallback.create_time_ms, 1_718_000_000_000,
        "缺 create_time 时回退 time"
    );
    let none = one_comment(serde_json::json!({}));
    assert_eq!(none.create_time_ms, 0, "两个字段都缺时为 0");
}

#[test]
fn comment_is_top_only_accepts_high_confidence_signals() {
    let truthy = [
        serde_json::json!({"top": true}),
        serde_json::json!({"is_top": true}),
        serde_json::json!({"pinned": true}),
        serde_json::json!({"tags": [{"text": "置顶"}]}),
        serde_json::json!({"show_tags": [{"text": " 置顶 "}]}),
    ];
    for extra in truthy {
        assert!(one_comment(extra.clone()).is_top, "{extra} 应判为置顶");
    }
    let falsy = [
        serde_json::json!({"status": 1}),
        serde_json::json!({"top": "true"}),
        serde_json::json!({"top": 1}),
        serde_json::json!({"top": false}),
        serde_json::json!({"tags": [{"text": "作者置顶"}]}),
        serde_json::json!({"tags": [{"name": "置顶"}]}),
        serde_json::json!({}),
    ];
    for extra in falsy {
        assert!(!one_comment(extra.clone()).is_top, "{extra} 不应判为置顶");
    }
}

#[test]
fn sub_comment_maps_id_user_id_and_reply_targets() {
    let v = serde_json::json!({"data": {"comments": [{
        "id": "c1",
        "content": "根",
        "like_count": 1,
        "user_info": {"nickname": "根用户"},
        "sub_comments": [
            {"id": "s1", "content": "甲", "like_count": 1,
             "user_info": {"nickname": "A", "user_id": "ua"},
             "target_comment_id": "c0", "reply_to_user_info": {"nickname": "被回复者甲"}},
            {"id": "s2", "content": "乙", "like_count": 1,
             "user_info": {"nickname": "B", "user_id": "ub"},
             "reply_id": "c9", "reply_user_info": {"nickname": "被回复者乙"}},
            {"id": "s3", "content": "丙", "like_count": 1,
             "user_info": {"nickname": "C", "user_id": "uc"},
             "target_comment": {"id": "c8", "user": {"nickname": "被回复者丙"}}},
            {"content": "丁", "like_count": 1, "user_info": {"nickname": "D"}}
        ]
    }]}});
    let comments = map_comments(&v);
    let subs = &comments[0].sub;
    assert_eq!(subs.len(), 4);
    assert_eq!(subs[0].id, "s1");
    assert_eq!(subs[0].user_id, "ua");
    assert_eq!(
        subs[0].reply_to_id, "c0",
        "reply_to_id 取 target_comment_id"
    );
    assert_eq!(
        subs[0].reply_to_user, "被回复者甲",
        "reply_to_user 取 reply_to_user_info.nickname"
    );
    assert_eq!(
        subs[1].reply_to_id, "c9",
        "缺 target_comment_id 时回退 reply_id"
    );
    assert_eq!(
        subs[1].reply_to_user, "被回复者乙",
        "回退 reply_user_info.nickname"
    );
    assert_eq!(subs[2].reply_to_id, "c8", "回退 target_comment.id");
    assert_eq!(
        subs[2].reply_to_user, "被回复者丙",
        "回退 target_comment.user.nickname"
    );
    assert_eq!(subs[3].id, "", "无 id 时为空串");
    assert_eq!(subs[3].user_id, "");
    assert_eq!(subs[3].reply_to_id, "");
    assert_eq!(subs[3].reply_to_user, "");
}

#[test]
fn sub_comments_keep_time_order_and_are_not_sorted_by_likes() {
    let v = serde_json::json!({"data": {"comments": [{
        "id": "c1",
        "content": "根",
        "like_count": 1,
        "user_info": {"nickname": "根用户"},
        "sub_comments": [
            {"id": "s1", "content": "最早", "like_count": 5, "create_time": 100, "user_info": {"nickname": "A"}},
            {"id": "s2", "content": "中间", "like_count": 50, "create_time": 200, "user_info": {"nickname": "B"}},
            {"id": "s3", "content": "最新", "like_count": 1, "create_time": 300, "user_info": {"nickname": "C"}}
        ]
    }]}});
    let comments = map_comments(&v);
    let got: Vec<&str> = comments[0].sub.iter().map(|s| s.content.as_str()).collect();
    assert_eq!(
        got,
        vec!["最早", "中间", "最新"],
        "楼中楼必须保持盖楼时间顺序"
    );
}

#[test]
fn comment_serialization_omits_default_new_fields() {
    let c = Comment {
        content: "c".to_string(),
        likes: 1,
        ip: "ip".to_string(),
        user: "u".to_string(),
        sub: vec![SubComment {
            content: "s".to_string(),
            likes: 2,
            user: "v".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_string(&c).unwrap(),
        r#"{"content":"c","likes":1,"ip":"ip","user":"u","sub":[{"content":"s","likes":2,"user":"v"}]}"#,
        "默认值必须被 skip_serializing_if 省略，输出与旧版逐字节相同"
    );
}

// ---------- 离线 mock：分页上限与根评论缺 id 容错 ----------

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard;
impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var("XHS_EDITH_BASE_URL_OVERRIDE");
            std::env::remove_var("XHS_DS_BASE_URL_OVERRIDE");
        }
    }
}

struct RoutedMock {
    base_url: String,
    paths: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for RoutedMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 按请求路径（去掉 query）与该路径的第几次请求返回响应体。
fn spawn_routed_mock<F>(responder: F) -> RoutedMock
where
    F: Fn(&str, usize) -> String + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let paths = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let p2 = paths.clone();
    let s2 = stop.clone();
    let handle = std::thread::spawn(move || {
        let started = std::time::Instant::now();
        while !s2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .unwrap();
                    let mut raw: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let target = text
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_string();
                    let path = target.split('?').next().unwrap_or("").to_string();
                    let seq = {
                        let mut guard = p2.lock().unwrap();
                        let n = guard.iter().filter(|p| **p == path).count();
                        guard.push(path.clone());
                        n
                    };
                    let body = responder(&path, seq);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if started.elapsed() > std::time::Duration::from_secs(120) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    std::thread::sleep(std::time::Duration::from_millis(30));
    RoutedMock {
        base_url: format!("http://{addr}"),
        paths,
        stop,
        handle: Some(handle),
    }
}

fn ds_script(_path: &str, _seq: usize) -> String {
    "function getdss() { return '1735689600000' }".to_string()
}

fn mock_session(tag: &str) -> (Session, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "xhs-comment-test-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("bin").join("cookies.json"),
        r#"{"cookies":[{"name":"a1","value":"test-a1"},{"name":"gid","value":"test-gid"}]}"#,
    )
    .unwrap();
    let s = build_session(Some(dir.to_str().unwrap())).expect("build_session");
    (s, dir)
}

const NOTE_URL: &str = "https://www.xiaohongshu.com/explore/abc123?xsec_token=tk";

fn count_paths(mock: &RoutedMock, prefix: &str) -> usize {
    mock.paths
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p.starts_with(prefix))
        .count()
}

#[tokio::test]
async fn comment_page_limit_stops_at_30_pages() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_routed_mock(|path, seq| {
        if path.contains("/api/sec/v1/ds") {
            return ds_script(path, seq);
        }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return serde_json::json!({"success": true, "data": {
                "has_more": true,
                "cursor": format!("cursor-{seq}"),
                "comments": [{
                    "id": format!("c{seq}"),
                    "content": "x",
                    "like_count": 1,
                    "user_info": {"nickname": "u"},
                    "sub_comment_has_more": false
                }]
            }})
            .to_string();
        }
        serde_json::json!({"success": true, "data": {}}).to_string()
    });
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &mock.base_url);
        std::env::set_var(
            "XHS_DS_BASE_URL_OVERRIDE",
            format!("{}/api/sec/v1/ds?appId=xhs-pc-web", mock.base_url),
        );
    }
    let _guard = EnvGuard;
    let (mut s, home) = mock_session("page-limit");
    let comments = get_comments_typed(&mut s, NOTE_URL).await.expect("应 Ok");
    assert_eq!(
        count_paths(&mock, "/api/sns/web/v2/comment/page"),
        30,
        "一级评论分页上限应为 30 页"
    );
    assert_eq!(comments.len(), 30, "每页一条，共 30 条");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn sub_comment_page_limit_stops_at_10_pages() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_routed_mock(|path, seq| {
        if path.contains("/api/sec/v1/ds") {
            return ds_script(path, seq);
        }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return serde_json::json!({"success": true, "data": {
                "has_more": false,
                "comments": [{
                    "id": "c1",
                    "content": "根",
                    "like_count": 1,
                    "user_info": {"nickname": "u"},
                    "sub_comment_has_more": true,
                    "sub_comment_cursor": "sub-0",
                    "sub_comments": []
                }]
            }})
            .to_string();
        }
        if path.starts_with("/api/sns/web/v2/comment/sub/page") {
            return serde_json::json!({"success": true, "data": {
                "has_more": true,
                "cursor": format!("sub-{}", seq + 1),
                "comments": [{
                    "id": format!("s{seq}"),
                    "content": format!("楼{seq}"),
                    "like_count": 1,
                    "user_info": {"nickname": "v"}
                }]
            }})
            .to_string();
        }
        serde_json::json!({"success": true, "data": {}}).to_string()
    });
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &mock.base_url);
        std::env::set_var(
            "XHS_DS_BASE_URL_OVERRIDE",
            format!("{}/api/sec/v1/ds?appId=xhs-pc-web", mock.base_url),
        );
    }
    let _guard = EnvGuard;
    let (mut s, home) = mock_session("sub-limit");
    let comments = get_comments_typed(&mut s, NOTE_URL).await.expect("应 Ok");
    assert_eq!(
        count_paths(&mock, "/api/sns/web/v2/comment/sub/page"),
        10,
        "楼中楼分页上限应为 10 页"
    );
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].sub.len(), 10, "每页一条子评论，共 10 条");
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn root_comment_without_id_skips_sub_expansion_without_error() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_routed_mock(|path, seq| {
        if path.contains("/api/sec/v1/ds") {
            return ds_script(path, seq);
        }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return serde_json::json!({"success": true, "data": {
                "has_more": false,
                "comments": [
                    {"id": "c1", "content": "有 id 甲", "like_count": 3,
                     "user_info": {"nickname": "甲"},
                     "sub_comment_has_more": true, "sub_comment_cursor": "sub-a", "sub_comments": []},
                    {"content": "缺 id", "like_count": 2,
                     "user_info": {"nickname": "乙"},
                     "sub_comment_has_more": true, "sub_comment_cursor": "sub-b", "sub_comments": []},
                    {"id": "c3", "content": "有 id 丙", "like_count": 1,
                     "user_info": {"nickname": "丙"},
                     "sub_comment_has_more": true, "sub_comment_cursor": "sub-c", "sub_comments": []}
                ]
            }})
            .to_string();
        }
        if path.starts_with("/api/sns/web/v2/comment/sub/page") {
            return serde_json::json!({"success": true, "data": {
                "has_more": false,
                "comments": [{
                    "id": "s1",
                    "content": "楼中楼",
                    "like_count": 1,
                    "user_info": {"nickname": "v"}
                }]
            }})
            .to_string();
        }
        serde_json::json!({"success": true, "data": {}}).to_string()
    });
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &mock.base_url);
        std::env::set_var(
            "XHS_DS_BASE_URL_OVERRIDE",
            format!("{}/api/sec/v1/ds?appId=xhs-pc-web", mock.base_url),
        );
    }
    let _guard = EnvGuard;
    let (mut s, home) = mock_session("missing-id");
    let comments = get_comments_typed(&mut s, NOTE_URL)
        .await
        .expect("根评论缺 id 不得报错");
    assert_eq!(comments.len(), 3, "三条一级评论都要返回");
    assert_eq!(
        count_paths(&mock, "/api/sns/web/v2/comment/sub/page"),
        2,
        "缺 id 的那条跳过楼中楼，其余两条各展开一次"
    );
    let missing = comments
        .iter()
        .find(|c| c.content == "缺 id")
        .expect("缺 id 的评论仍在列表里");
    assert_eq!(missing.id, "", "缺 id 时 id 为空串");
    assert!(missing.sub.is_empty(), "缺 id 的评论不产生楼中楼");
    for c in comments.iter().filter(|c| c.content != "缺 id") {
        assert_eq!(c.sub.len(), 1, "{} 的楼中楼照常展开", c.content);
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn all_root_comments_without_id_still_ok() {
    let _lock = ENV_LOCK.lock().await;
    let mock = spawn_routed_mock(|path, seq| {
        if path.contains("/api/sec/v1/ds") {
            return ds_script(path, seq);
        }
        if path.starts_with("/api/sns/web/v2/comment/page") {
            return serde_json::json!({"success": true, "data": {
                "has_more": false,
                "comments": [
                    {"content": "缺 id 甲", "like_count": 2, "user_info": {"nickname": "甲"},
                     "sub_comment_has_more": true, "sub_comment_cursor": "sub-a"},
                    {"content": "缺 id 乙", "like_count": 1, "user_info": {"nickname": "乙"},
                     "sub_comment_has_more": true, "sub_comment_cursor": "sub-b"}
                ]
            }})
            .to_string();
        }
        serde_json::json!({"success": true, "data": {}}).to_string()
    });
    unsafe {
        std::env::set_var("XHS_EDITH_BASE_URL_OVERRIDE", &mock.base_url);
        std::env::set_var(
            "XHS_DS_BASE_URL_OVERRIDE",
            format!("{}/api/sec/v1/ds?appId=xhs-pc-web", mock.base_url),
        );
    }
    let _guard = EnvGuard;
    let (mut s, home) = mock_session("all-missing-id");
    let comments = get_comments_typed(&mut s, NOTE_URL)
        .await
        .expect("全列表缺 id 仍应 Ok");
    assert_eq!(comments.len(), 2);
    assert!(comments.iter().all(|c| c.id.is_empty()));
    assert_eq!(
        count_paths(&mock, "/api/sns/web/v2/comment/sub/page"),
        0,
        "全部缺 id 时不发任何楼中楼请求"
    );
    let _ = std::fs::remove_dir_all(&home);
}

// ===================== Task 10：高清图优选（§29.2） =====================

/// info_list 里 image_scene 精确等于 "WB_PRV" 的第一项非空 url 被取；http:// 归一为 https://。
#[test]
fn extract_image_hd_url_prefers_wb_prv_and_upgrades_scheme() {
    let img = serde_json::json!({
        "url_default": "http://cdn/default.webp",
        "trace_id": "trace-1",
        "info_list": [
            {"image_scene": "WB_DFT", "url": "http://cdn/dft.webp"},
            {"image_scene": "WB_PRV", "url": "http://cdn/prv.webp!nc_n_webp_prv_1"},
            {"image_scene": "WB_PRV", "url": "http://cdn/second.webp"}
        ]
    });
    assert_eq!(
        extract_image_hd_url(&img),
        "https://cdn/prv.webp!nc_n_webp_prv_1",
        "取第一个 WB_PRV，且绝不截断 ! 后缀"
    );
    let camel = serde_json::json!({"infoList": [{"imageScene": "WB_PRV", "url": "https://cdn/camel.webp"}]});
    assert_eq!(extract_image_hd_url(&camel), "https://cdn/camel.webp");
    let skip_empty = serde_json::json!({"info_list": [
        {"image_scene": "WB_PRV", "url": ""},
        {"image_scene": "WB_PRV", "url": "https://cdn/next.webp"}
    ]});
    assert_eq!(extract_image_hd_url(&skip_empty), "https://cdn/next.webp");
}

/// 无 WB_PRV 时：仅当 info_list 第一项缺 image_scene 且 url 非空才作候选。
#[test]
fn extract_image_hd_url_falls_back_to_first_item_only_when_scene_missing() {
    let no_scene = serde_json::json!({"url_default": "https://cdn/d.webp", "info_list": [
        {"url": "https://cdn/first.webp"}
    ]});
    assert_eq!(extract_image_hd_url(&no_scene), "https://cdn/first.webp");
    let labeled = serde_json::json!({"url_default": "https://cdn/d.webp", "info_list": [
        {"image_scene": "WB_DFT", "url": "https://cdn/first.webp"}
    ]});
    assert_eq!(extract_image_hd_url(&labeled), "");
    let empty_url = serde_json::json!({"info_list": [{"url": ""}]});
    assert_eq!(extract_image_hd_url(&empty_url), "");
    let later_prv = serde_json::json!({"info_list": [
        {"url": "https://cdn/first.webp"},
        {"image_scene": "WB_PRV", "url": "https://cdn/prv.webp"}
    ]});
    assert_eq!(extract_image_hd_url(&later_prv), "https://cdn/prv.webp");
}

/// 结果与默认 URL 完全相同时返回 ""；绝不臆造 URL。
#[test]
fn extract_image_hd_url_returns_empty_when_same_as_default_or_absent() {
    let same = serde_json::json!({
        "url_default": "https://cdn/same.webp",
        "info_list": [{"image_scene": "WB_PRV", "url": "https://cdn/same.webp"}]
    });
    assert_eq!(extract_image_hd_url(&same), "", "与默认 URL 相同不重复存");
    let same_default_camel = serde_json::json!({
        "urlDefault": "https://cdn/same.webp",
        "info_list": [{"image_scene": "WB_PRV", "url": "https://cdn/same.webp"}]
    });
    assert_eq!(extract_image_hd_url(&same_default_camel), "");
    let same_plain_url = serde_json::json!({
        "url": "https://cdn/same.webp",
        "info_list": [{"image_scene": "WB_PRV", "url": "https://cdn/same.webp"}]
    });
    assert_eq!(extract_image_hd_url(&same_plain_url), "");
    assert_eq!(
        extract_image_hd_url(&serde_json::json!({"url_default": "u"})),
        ""
    );
    assert_eq!(
        extract_image_hd_url(&serde_json::json!({"info_list": []})),
        ""
    );
    assert_eq!(
        extract_image_hd_url(&serde_json::json!({"info_list": "x"})),
        ""
    );
    assert_eq!(extract_image_hd_url(&serde_json::json!({})), "");
    let trace_only = serde_json::json!({"url_default": "https://cdn/d.webp", "trace_id": "t1"});
    assert_eq!(
        extract_image_hd_url(&trace_only),
        "",
        "绝不用 trace_id 拼 CDN"
    );
    let trailing = serde_json::json!({"info_list": [{"image_scene": "WB_PRV", "url": "https://cdn/a.webp  "}]});
    assert_eq!(extract_image_hd_url(&trailing), "https://cdn/a.webp");
}

/// Note.image_hd_urls 与 note.images 同过滤条件、同索引对齐。
#[test]
fn map_note_image_hd_urls_aligns_with_images_and_filters_placeholders() {
    let v = serde_json::json!({
        "success": true,
        "data": {"items": [{"note_card": {
            "title": "t",
            "image_list": [
                {"url_default": "d1", "info_list": [{"image_scene": "WB_PRV", "url": "http://cdn/h1"}]},
                {"url_default": "d2"},
                {"url_default": "", "urlDefault": "", "url": "", "info_list": [
                    {"image_scene": "WB_PRV", "url": "https://cdn/never"}
                ]},
                {"url": "d4", "info_list": [{"image_scene": "WB_DFT", "url": "https://cdn/dft"}]},
                {"url_default": "d5", "info_list": [{"image_scene": "WB_PRV", "url": "https://cdn/h5"}]}
            ]
        }}]}
    });
    let note = map_note(&v).expect("note");
    assert_eq!(
        note.images,
        vec!["d1", "d2", "d4", "d5"],
        "images 提取逻辑不变"
    );
    assert_eq!(
        note.image_hd_urls,
        vec!["https://cdn/h1", "", "", "https://cdn/h5"],
        "与 images 同长同索引，无高清位次用空串占位"
    );
    let none = serde_json::json!({
        "success": true,
        "data": {"items": [{"note_card": {"title": "t", "image_list": [
            {"url_default": "d1"},
            {"url_default": "d2", "info_list": [{"image_scene": "WB_DFT", "url": "https://cdn/x"}]}
        ]}}]}
    });
    let note2 = map_note(&none).expect("note");
    assert!(note2.image_hd_urls.is_empty(), "全部无高清候选应清空");
    let s = serde_json::to_string(&note2).unwrap();
    assert!(
        !s.contains("image_hd_urls"),
        "全空时序列化不得出现该键: {s}"
    );
    let s1 = serde_json::to_string(&note).unwrap();
    assert!(s1.contains("image_hd_urls"), "有高清候选时必须序列化: {s1}");
}

/// image_list 为空时序列化逐字节不变（§29.1 第 2 条硬红线）。
#[test]
fn map_note_empty_image_list_serialization_unchanged_with_hd_field() {
    let raw = r#"{
        "success": true,
        "data": {"items": [{"id": "note1", "note_card": {
            "title": " 详情标题 ",
            "desc": " 描述 ",
            "type": "normal",
            "user": {"nickname": "作者甲"},
            "ip_location": "广东",
            "interact_info": {"liked_count": "100", "collected_count": "20", "comment_count": "3"},
            "image_list": []
        }}]}
    }"#;
    let v: serde_json::Value = serde_json::from_str(raw).unwrap();
    let note = map_note(&v).expect("note");
    assert!(note.images.is_empty());
    assert!(note.image_hd_urls.is_empty());
    assert_eq!(
        serde_json::to_string(&note).unwrap(),
        r#"{"title":"详情标题","desc":"描述","user":"作者甲","ip":"广东","type":"normal","liked":100,"collected":20,"comments":3,"images":[]}"#,
        "加字段后空图笔记序列化必须逐字节不变"
    );
}

// ---------- Task 5：parse_search_has_more（纯函数，0 网络） ----------

#[test]
fn parse_search_has_more_reads_bool() {
    let t = serde_json::json!({"data": {"has_more": true}});
    let f = serde_json::json!({"data": {"has_more": false}});
    assert!(parse_search_has_more(&t, 20));
    assert!(parse_search_has_more(&t, 0), "显式 true 不受长度影响");
    // 布尔值优先于长度兜底：即使 raw_items_len 满页也以显式 false 为准。
    assert!(!parse_search_has_more(&f, 20));
    assert!(!parse_search_has_more(&f, 0));
}

#[test]
fn parse_search_has_more_reads_integers_and_strings() {
    let one = serde_json::json!({"data": {"has_more": 1}});
    let zero = serde_json::json!({"data": {"has_more": 0}});
    assert!(parse_search_has_more(&one, 0), "整数 1 必须判 true（旧 as_bool 会漏判）");
    assert!(!parse_search_has_more(&zero, 20), "整数 0 必须判 false");

    for raw in ["true", "1"] {
        let v = serde_json::json!({"data": {"has_more": raw}});
        assert!(parse_search_has_more(&v, 0), "字符串 {raw:?} → true");
    }
    for raw in ["false", "0"] {
        let v = serde_json::json!({"data": {"has_more": raw}});
        assert!(!parse_search_has_more(&v, 20), "字符串 {raw:?} → false");
    }
}

#[test]
fn parse_search_has_more_falls_back_to_raw_items_len() {
    // 缺字段 / 类型不可识别 → 由 raw_items_len 保守兜底（满页才继续翻）。
    let missing = serde_json::json!({"data": {"items": []}});
    assert!(!parse_search_has_more(&missing, 0), "缺字段且 0 条 → false");
    assert!(!parse_search_has_more(&missing, 5), "缺字段且 5 条 → false");
    assert!(parse_search_has_more(&missing, 20), "缺字段且满页 20 条 → true（保守，由页数上限兜底）");

    for v in [
        serde_json::json!({"data": {}}),
        serde_json::json!({}),
        serde_json::json!({"data": {"has_more": null}}),
        serde_json::json!({"data": {"has_more": -1}}),
        serde_json::json!({"data": {"has_more": 1.5}}),
        serde_json::json!({"data": {"has_more": "yes"}}),
        serde_json::json!({"data": {"has_more": []}}),
    ] {
        assert!(!parse_search_has_more(&v, 19), "{v} 且 19 条 → false");
        assert!(parse_search_has_more(&v, 20), "{v} 且 20 条 → true");
    }
}
