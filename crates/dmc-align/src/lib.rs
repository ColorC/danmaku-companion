pub mod align;
pub mod danmaku;
pub mod model;
pub mod normalize;
pub mod retime;
pub mod streaming;

pub use align::{align_ocr_to_story, merge_ocr_spans, AlignConfig, AlignOutput, StoryIndex};
pub use danmaku::{map_video_danmaku, merge_danmaku_tracks, MapConfig, MergeConfig, PauseTailPolicy};
pub use model::{
    AlignStats, AlignedAnchor, BiliDanmaku, FixedDanmakuRecord, MapStats, MatchedLine, MergeStats,
    OcrFrame, OcrSpan, SpanAlignment, StoryLine,
};
pub use retime::{
    build_line_windows, map_offset, retime_to_video, AnchorPoint, LineWindow, RetimeConfig,
    RetimeStats, RetimedDanmaku, StoryDanmaku,
};
pub use streaming::{OnlineAnchor, StreamingAlignConfig, StreamingAlignStats, StreamingAligner};

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_story(lines: &[(&str, usize, &str, &str)]) -> Vec<StoryLine> {
        lines
            .iter()
            .map(|(sid, idx, spk, txt)| StoryLine {
                game: "arknights".into(),
                chapter_id: "main_test".into(),
                chapter_name: "测试章节".into(),
                story_id: (*sid).into(),
                story_code: "T-1".into(),
                story_name: "测试剧情".into(),
                avg_tag: "行动前".into(),
                line_index: *idx,
                speaker: (*spk).into(),
                text: (*txt).into(),
                kind: if spk.is_empty() {
                    "narration".into()
                } else {
                    "dialogue".into()
                },
                raw_id: None,
            })
            .collect()
    }

    fn mk_frame(t_ms: u64, spk: &str, txt: &str) -> OcrFrame {
        OcrFrame {
            t_ms,
            speaker: spk.into(),
            text: txt.into(),
            conf: 0.95,
            frame_idx: None,
        }
    }

    fn sample_script() -> Vec<StoryLine> {
        mk_story(&[
            ("st_01", 0, "杜宾", "可恶……这里，究竟怎么了？"),
            ("st_01", 1, "阿米娅", "怎么回事……？！为什么整合运动会袭击平民？"),
            ("st_01", 2, "杜宾", "遮遮掩掩这么多年，还是露出本性了吗？"),
            ("st_01", 3, "凯尔希", "Dr.{@nickname}，你必须保持冷静，听从现场指挥。"),
            ("st_01", 4, "阿米娅", "博士，前面就是撤离通道了，请跟我来！"),
            ("st_01", 5, "杜宾", "注意左侧掩体，敌人增援正在靠近。"),
            ("st_01", 6, "阿米娅", "医疗干员，优先照顾受伤的平民！"),
            ("st_01", 7, "医疗干员", "明白！担架已经准备好了！"),
            ("st_01", 8, "凯尔希", "切尔诺伯格的局势已经失控，我们必须立刻撤离。"),
            ("st_01", 9, "阿米娅", "所有人跟紧罗德岛小队，不要掉队！"),
            ("st_02", 0, "特蕾西娅", "源石的低语在伦蒂尼姆上空回荡，旧时代终将落幕。"),
            ("st_02", 1, "凯尔希", "这不是我们所期望的终局，但我们别无选择。"),
            ("st_02", 2, "阿米娅", "哪怕只有一线希望，我也会紧握这把剑走下去。"),
        ])
    }

    #[test]
    fn handles_typewriter_pauses_battle_null_skip_and_rewind() {
        let index = StoryIndex::build(sample_script());
        let frames = vec![
            // 片头无关画面（应判 NULL）
            mk_frame(1_000, "", "欢迎来到本期实况直播间点个关注"),
            // 第 0 句：打字机逐字展开
            mk_frame(5_000, "杜宾", "可恶……这里"),
            mk_frame(6_000, "杜宾", "可恶……这里，究竟怎么了"),
            // 第 1 句 + UP 暂停吐槽持续 20 秒
            mk_frame(9_000, "阿米娅", "怎么回事？！为什么整合运动会袭击平民"),
            mk_frame(12_000, "阿米娅", "怎么回事？！为什么整合运动会袭击平民"),
            mk_frame(28_000, "阿米娅", "怎么回事？！为什么整合运动会袭击平民"),
            // 第 2 句（OCR 轻微错字）
            mk_frame(31_000, "杜宾", "遮遮掩掩这么多年，还是露出木性了吗"),
            // 第 3 句含 {@nickname} 替换成 UP 主昵称「杨颜同学」
            mk_frame(35_000, "凯尔希", "Dr.杨颜同学，你必须保持冷静，听从现场指挥"),
            // 战斗/菜单画面（NULL 间隙）
            mk_frame(40_000, "", "部署费用 24 生命值 3 剩余敌人 18"),
            mk_frame(45_000, "", "行动胜利 获得理智 信任度提升"),
            // 跳过第 4、5 句，直接到第 6、7 句
            mk_frame(52_000, "阿米娅", "医疗干员，优先照顾受伤的平民"),
            mk_frame(56_000, "医疗干员", "明白！担架已经准备好了"),
            // 跳段到 st_02
            mk_frame(65_000, "特蕾西娅", "源石的低语在伦蒂尼姆上空回荡，旧时代终将落幕"),
            mk_frame(70_000, "凯尔希", "这不是我们所期望的终局，但我们别无选择"),
            mk_frame(75_000, "阿米娅", "哪怕只有一线希望，我也会紧握这把剑走下去"),
            // UP 主回看 st_01 第 0~2 句（持续 3 句应克服 rewind_penalty）
            mk_frame(90_000, "杜宾", "可恶……这里，究竟怎么了"),
            mk_frame(94_000, "阿米娅", "怎么回事？！为什么整合运动会袭击平民"),
            mk_frame(98_000, "杜宾", "遮遮掩掩这么多年，还是露出本性了吗"),
        ];

        let out = align_ocr_to_story(&index, &frames, &AlignConfig::default());
        let seq: Vec<(&str, usize, usize)> = out
            .anchors
            .iter()
            .map(|a| (a.story_id.as_str(), a.line_index, a.visit_index))
            .collect();

        assert_eq!(
            seq,
            vec![
                ("st_01", 0, 0),
                ("st_01", 1, 0),
                ("st_01", 2, 0),
                ("st_01", 3, 0),
                ("st_01", 6, 0),
                ("st_01", 7, 0),
                ("st_02", 0, 0),
                ("st_02", 1, 0),
                ("st_02", 2, 0),
                ("st_01", 0, 1),
                ("st_01", 1, 1),
                ("st_01", 2, 1),
            ]
        );
        // 第 1 句跨度应包含 UP 暂停期间（9s ~ 28s）
        assert_eq!(out.anchors[1].t_start_ms, 9_000);
        assert_eq!(out.anchors[1].t_end_ms, 28_000);
        assert!(out.stats.rewinds >= 1);
        assert!(out.stats.null_spans >= 3);
    }

    #[test]
    fn maps_danmaku_drops_up_pause_tail_and_merges_two_videos() {
        let index = StoryIndex::build(sample_script());

        // UP-A（有长时间暂停解说：line 0 停留 40s，line 1 从 42s 开始）
        let anchors_a = vec![
            AlignedAnchor {
                anchor_idx: 0,
                story_id: "st_01".into(),
                line_index: 0,
                global_line_idx: 0,
                visit_index: 0,
                t_start_ms: 10_000,
                t_end_ms: 50_000,
                similarity: 0.98,
                span_count: 5,
                speaker: "杜宾".into(),
                ref_text: "可恶……这里，究竟怎么了？".into(),
                ocr_text: "可恶……这里，究竟怎么了？".into(),
                transition: "start".into(),
            },
            AlignedAnchor {
                anchor_idx: 1,
                story_id: "st_01".into(),
                line_index: 1,
                global_line_idx: 1,
                visit_index: 0,
                t_start_ms: 52_000,
                t_end_ms: 58_000,
                similarity: 0.96,
                span_count: 2,
                speaker: "阿米娅".into(),
                ref_text: "怎么回事……？！为什么整合运动会袭击平民？".into(),
                ocr_text: "怎么回事？！为什么整合运动会袭击平民".into(),
                transition: "next".into(),
            },
        ];

        // UP-B（纯剧情无暂停：line 0 在 2s~7s，line 1 在 8s~14s）
        let anchors_b = vec![
            AlignedAnchor {
                anchor_idx: 0,
                story_id: "st_01".into(),
                line_index: 0,
                global_line_idx: 0,
                visit_index: 0,
                t_start_ms: 2_000,
                t_end_ms: 7_000,
                similarity: 0.99,
                span_count: 2,
                speaker: "杜宾".into(),
                ref_text: "可恶……这里，究竟怎么了？".into(),
                ocr_text: "可恶……这里，究竟怎么了？".into(),
                transition: "start".into(),
            },
            AlignedAnchor {
                anchor_idx: 1,
                story_id: "st_01".into(),
                line_index: 1,
                global_line_idx: 1,
                visit_index: 0,
                t_start_ms: 8_000,
                t_end_ms: 14_000,
                similarity: 0.97,
                span_count: 2,
                speaker: "阿米娅".into(),
                ref_text: "怎么回事……？！为什么整合运动会袭击平民？".into(),
                ocr_text: "怎么回事？！为什么整合运动会袭击平民".into(),
                transition: "next".into(),
            },
        ];

        let dm_a = vec![
            BiliDanmaku { id: Some(1), id_str: Some("a1".into()), progress_ms: 11_500, mode: 1, fontsize: 25, color: 0xFFFFFF, mid_hash: "u1".into(), content: "来了来了！".into(), ctime: 0, weight: 5, pool: 0 },
            // 落在 UP 暂停 35 秒后的解说吐槽弹幕，应被截断丢弃
            BiliDanmaku { id: Some(2), id_str: Some("a2".into()), progress_ms: 45_000, mode: 1, fontsize: 25, color: 0xFFFFFF, mid_hash: "u2".into(), content: "杨颜别聊了快点下一句".into(), ctime: 0, weight: 5, pool: 0 },
            BiliDanmaku { id: Some(3), id_str: Some("a3".into()), progress_ms: 54_000, mode: 1, fontsize: 25, color: 0xFFFFFF, mid_hash: "u3".into(), content: "整合运动太狠了".into(), ctime: 0, weight: 5, pool: 0 },
        ];
        let dm_b = vec![
            // 与 UP-A 在 line 0 +1500ms 附近的跨视频重复弹幕（不同标点，规范化相同）
            BiliDanmaku { id: Some(10), id_str: Some("b1".into()), progress_ms: 3_800, mode: 1, fontsize: 25, color: 0xFFFFFF, mid_hash: "u9".into(), content: "来了来了".into(), ctime: 0, weight: 5, pool: 0 },
            BiliDanmaku { id: Some(11), id_str: Some("b2".into()), progress_ms: 10_200, mode: 1, fontsize: 25, color: 0xFFFFFF, mid_hash: "u8".into(), content: "梦开始的地方".into(), ctime: 0, weight: 5, pool: 0 },
        ];

        let (mapped_a, st_a) = map_video_danmaku(&anchors_a, &dm_a, "BV_A#p1", &MapConfig::default());
        assert_eq!(st_a.mapped_total, 2);
        assert_eq!(st_a.dropped_in_up_pause_tail, 1);

        let (mapped_b, st_b) = map_video_danmaku(&anchors_b, &dm_b, "BV_B#p1", &MapConfig::default());
        assert_eq!(st_b.mapped_total, 2);

        let (merged, m_stats) = merge_danmaku_tracks(&index, &[mapped_a, mapped_b], &MergeConfig::default());
        assert_eq!(m_stats.input_total, 4);
        assert_eq!(m_stats.dedup_cross_video_window, 1);
        assert_eq!(m_stats.output_total, 3);
        assert_eq!(merged[0].story_id, "st_01");
        assert_eq!(merged[0].line_index, 0);
        assert_eq!(merged[0].merged_count, 2);
        assert_eq!(merged[1].line_index, 1);
        assert_eq!(merged[2].line_index, 1);
    }

    #[test]
    fn resists_single_noisy_jump_and_handles_speaker_leak_and_short_lines() {
        let script = mk_story(&[
            ("st_01", 0, "特蕾西娅", "阿米娅，今天功课做得怎么样？"),
            ("st_01", 1, "阿米娅", "大家都对我很好，作业也都写完了！"),
            ("st_01", 2, "特蕾西娅", "……嗯。"),
            ("st_01", 3, "阿米娅", "我想给你讲一个关于小布娃娃的故事。"),
            ("st_02", 0, "特雷西斯", "那些曾坚信你的道路的战士，如今都走到了你的面前。"),
        ]);
        let index = StoryIndex::build(script);
        let frames = vec![
            // 说话人不小心混进了正文框
            mk_frame(1_000, "", "特蕾西娅阿米娅今天功课做得怎么样"),
            mk_frame(4_000, "阿米娅", "大家都对我很好，作业也都写完了"),
            // 偶发一帧误识别成了远处的 st_02 噪声（单帧不应压过 split_penalty）
            mk_frame(6_000, "", "那些曾坚信你的道路的战士如今都走到了你的面前"),
            // 极短台词「……嗯。」（只有 1 个有效汉字，靠局部窗口 + 说话人命中）
            mk_frame(7_500, "特蕾西娅", "……嗯。"),
            mk_frame(10_000, "阿米娅", "我想给你讲一个关于小布娃娃的故事"),
        ];
        let out = align_ocr_to_story(&index, &frames, &AlignConfig::default());
        let seq: Vec<(&str, usize)> = out
            .anchors
            .iter()
            .map(|a| (a.story_id.as_str(), a.line_index))
            .collect();
        assert_eq!(
            seq,
            vec![("st_01", 0), ("st_01", 1), ("st_01", 2), ("st_01", 3)]
        );
        assert_eq!(out.stats.large_jumps, 0);
        assert_eq!(out.stats.rewinds, 0);
    }

    #[test]
    fn preserves_same_video_hype_spam_while_deduping_cross_video() {
        let index = StoryIndex::build(sample_script());
        let anchor = vec![AlignedAnchor {
            anchor_idx: 0,
            story_id: "st_01".into(),
            line_index: 0,
            global_line_idx: 0,
            visit_index: 0,
            t_start_ms: 5_000,
            t_end_ms: 12_000,
            similarity: 0.99,
            span_count: 1,
            speaker: "杜宾".into(),
            ref_text: "可恶……这里，究竟怎么了？".into(),
            ocr_text: "可恶……这里，究竟怎么了？".into(),
            transition: "start".into(),
        }];

        // 同视频两位不同观众在 500ms 内都刷「泪目」，应保留两条弹幕量
        let dm_a = vec![
            BiliDanmaku { id: Some(1), id_str: Some("a1".into()), progress_ms: 6_000, mode: 1, fontsize: 25, color: 0xFFFFFF, mid_hash: "u1".into(), content: "泪目".into(), ctime: 0, weight: 5, pool: 0 },
            BiliDanmaku { id: Some(2), id_str: Some("a2".into()), progress_ms: 6_400, mode: 1, fontsize: 25, color: 0xFFFFFF, mid_hash: "u2".into(), content: "泪目！！".into(), ctime: 0, weight: 5, pool: 0 },
        ];
        // 另一视频同窗口又来一条「泪目」，跨视频去重折叠
        let dm_b = vec![
            BiliDanmaku { id: Some(3), id_str: Some("b1".into()), progress_ms: 6_200, mode: 1, fontsize: 25, color: 0xFFFFFF, mid_hash: "u9".into(), content: "泪目！".into(), ctime: 0, weight: 5, pool: 0 },
        ];

        let (ma, _) = map_video_danmaku(&anchor, &dm_a, "BV_A#p1", &MapConfig::default());
        let (mb, _) = map_video_danmaku(&anchor, &dm_b, "BV_B#p1", &MapConfig::default());
        let (merged, st) = merge_danmaku_tracks(&index, &[ma, mb], &MergeConfig::default());
        assert_eq!(st.input_total, 3);
        assert_eq!(st.dedup_cross_video_window, 1);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].merged_count, 2);
    }
}
