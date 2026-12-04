"""R2 发布前必修：干员池独有性、见证历史/请输入文本移出实时规则、选中干员 4 秒有效期、黑屏清屏、普通玩家语料调权。"""
from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

from tools.formulaic.build_arknights_w12_rules import SELECTED_OPERATOR_TTL_SECS, enforce_selected_operator_ttl
from tools.formulaic.build_entity_pools import (
    GenericityModel,
    filter_generic_operator_pools,
    operator_template,
)
from tools.formulaic import mine_formulaic, reweight_by_casual

REPO = Path(__file__).resolve().parents[2]
TERMS = sorted(["伊内丝", "风笛", "银灰", "银老板", "斯卡蒂", "蒂蒂", "麦哲伦", "麦麦", "古米", "能天使", "夜莺"], key=len, reverse=True)


def _model():
    op_texts = {
        "伊内丝": ["伊内丝可爱", "伊内丝铺地板！", "伊内丝太强了", "懂了，伊内丝"],
        "风笛": ["风笛可爱捏", "风笛这能活？", "风笛太强了", "懂了风笛"],
        "银灰": ["银老板可爱", "真银斩！", "银灰太强了！", "懂了 银灰"],
        "斯卡蒂": ["蒂蒂可爱", "蒂蒂", "带斯卡蒂"],
        "古米": ["带古米", "古米：多吃点多吃点"],
        "能天使": ["带能天使"],
        "夜莺": ["带夜莺", "鸟笼能抗四五下"],
        "麦哲伦": ["带麦哲伦", "她是麦麦她很可爱！"],
    }
    return GenericityModel(op_texts, TERMS, all_units_min=4, high_share=0.0)


def test_operator_template_replaces_any_alias_and_strips_fillers():
    assert operator_template("小刻太可爱啦！！", ["小刻"]) == "<X>可爱"
    assert operator_template("银老板可爱捏", TERMS) == "<X>可爱"
    assert operator_template("蒂蒂", TERMS) == "<X>"
    assert operator_template("德狗————", ["德狗"]) == "<X>"


def test_generic_lines_removed_unique_lines_kept():
    m = _model()
    # 同一模板出现在 >=3 个干员：名字换谁都成立
    assert m.reason("风笛可爱捏") == "template"
    assert m.reason("伊内丝太强了") == "template"
    assert m.reason("懂了，伊内丝") == "template"
    # 去掉名字后的每个片段在很多干员里都有：带X
    assert m.reason("带古米") == "template"
    # 独有内容与只喊外号保留
    assert m.reason("伊内丝铺地板！") is None
    assert m.reason("风笛这能活？") is None
    assert m.reason("蒂蒂") is None


def test_filter_reports_before_after_and_drops_small_pools():
    m = _model()
    pools = {
        "风笛": [{"text": t} for t in ["风笛可爱捏", "风笛这能活？", "风笛太强了", "风笛"]],
        "伊内丝": [{"text": t} for t in ["伊内丝铺地板！", "伊内丝可爱", "伊内丝增加容错", "伊内丝又来上分了"]],
    }
    out, rep = filter_generic_operator_pools(pools, m, min_pool_size=3)
    assert "风笛" not in out and rep["pools_dropped_below_min"] == ["风笛"]
    assert [e["text"] for e in out["伊内丝"]] == ["伊内丝铺地板！", "伊内丝增加容错", "伊内丝又来上分了"]
    assert rep["lines_before"] == 8 and rep["lines_after"] == 3


def _all_rule_texts():
    for f in sorted((REPO / "examples").glob("*/rules.json")):
        rules = json.loads(f.read_text(encoding="utf-8"))

        def walk(o, rid):
            if isinstance(o, dict):
                if "text" in o and "weight" in o:
                    yield f.parent.name, rid, o["text"]
                for v in o.values():
                    yield from walk(v, rid)
            elif isinstance(o, list):
                for v in o:
                    yield from walk(v, rid)

        for r in rules:
            yield from walk(r, r.get("id"))


@pytest.mark.parametrize("phrase", ["见证历史", "请输入文本"])
def test_live_rule_packs_never_say_history_or_placeholder(phrase):
    """见证历史：只属于真纪录时刻（剧情固定轨、纪录视频），对玩家自己的局太怪。
    请输入文本：观众对 UP 主剪辑点/字幕空档的调侃，玩家自己的局里没有对应信号（见 END-R2）。"""
    hits = [h for h in _all_rule_texts() if phrase in h[2]]
    assert not hits, f"实时规则里不该出现「{phrase}」: {hits}"


def test_arknights_selected_operator_ttl_is_4s_and_blackout_clears_screen():
    rules = json.loads((REPO / "examples/formulaic-arknights/rules.json").read_text(encoding="utf-8"))
    assert SELECTED_OPERATOR_TTL_SECS == 4.0
    assert enforce_selected_operator_ttl(rules) == 0, "rules.json 里还有超过 4 秒的 selected_operator 有效期"
    cut = next(r for r in rules if r["id"] == "ak_battle_blackscreen_cutoff")
    assert any(a.get("kind") == "cancel_pending" and a.get("clear_on_screen") for a in cut["actions"])


def test_enforce_ttl_rewrites_state_reads_only():
    rules = [{"actions": [
        {"kind": "field_danmaku_pool", "key_field": "selected_operator", "key_source": "state", "max_key_stale_secs": 35.0},
        {"kind": "field_danmaku_pool", "key_field": "selected_operator", "key_source": "event"},
        {"kind": "field_danmaku_pool", "key_field": "stage_code", "max_key_stale_secs": 35.0},
    ]}]
    assert enforce_selected_operator_ttl(rules) == 1
    acts = rules[0]["actions"]
    assert acts[0]["max_key_stale_secs"] == 4.0 and "max_key_stale_secs" not in acts[1]
    assert acts[2]["max_key_stale_secs"] == 35.0


def _tpl(t, elite, casual, casual_df=2):
    return {"template": t, "games": {"arknights": elite + casual}, "corpora": {"corpus": elite, "corpus_casual": casual},
            "df_by_corpus": {"corpus_casual": casual_df}}


def test_reweight_factors_follow_casual_share_and_are_clamped():
    f = reweight_by_casual.template_factors([
        _tpl("见证", 400, 0), _tpl("哈哈", 50, 200), _tpl("好轴", 40, 10), _tpl("稀有", 1, 1), _tpl("口头禅", 0, 30, casual_df=1),
        _tpl("填充", 500, 500),
    ])
    assert f["见证"]["factor"] == 0.5
    assert f["哈哈"]["factor"] == 2.0
    assert 0.5 < f["好轴"]["factor"] <= 1.5
    assert "稀有" not in f  # 证据不足不动
    assert f["口头禅"]["factor"] == 1.0  # 只在一个普通玩家视频里出现，不上调


def test_reweight_refuses_second_run(tmp_path):
    pack = tmp_path / "pack"
    pack.mkdir()
    (pack / "manifest.json").write_text(json.dumps({"reweight": {"by": "x"}}), encoding="utf-8")
    assert reweight_by_casual.main(["--templates", "nope.json", "--aliases", "nope.json", "--pack", str(pack)]) == 1


def test_miner_accepts_multiple_corpora_and_labels_them(tmp_path, monkeypatch):
    for corpus, bv, text in [("corpus", "BVaaa", "见证历史"), ("corpus_casual", "BVbbb", "危")]:
        d = tmp_path / corpus / bv
        d.mkdir(parents=True)
        (d / "info.json").write_text(json.dumps({"title": "明日方舟"}), encoding="utf-8")
        rows = [{"progress_ms": 1000 + i * 100, "mid_hash": f"u{i}", "content": text} for i in range(5)]
        (d / "p1.danmaku.jsonl").write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in rows), encoding="utf-8")
    out = tmp_path / "out"
    monkeypatch.setattr(sys, "argv", ["mine", "--corpus", str(tmp_path / "corpus"), "--corpus", str(tmp_path / "corpus_casual"),
                                      "--out", str(out)])
    mine_formulaic.main()
    data = json.loads((out / "templates.json").read_text(encoding="utf-8"))
    by = {t["template"]: t for t in data["templates"]}
    assert by["危"]["corpora"] == {"corpus_casual": 5} and by["危"]["df_by_corpus"] == {"corpus_casual": 1}
    assert data["total_by_corpus"] == {"corpus": 5, "corpus_casual": 5}
    assert by["危"]["burst_videos"] == 1
