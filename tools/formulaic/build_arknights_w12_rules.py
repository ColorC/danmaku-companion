#!/usr/bin/env python3
"""W12/W13: 为 examples/formulaic-arknights/rules.json 接入通用实体感知、情绪分层与 W13 规则收尾。

约束与设计：
- 保留 `ak_battle_mission_failed` 中的 `"放弃行动"`（确认框上出现普通翻车弹幕是对 I QUIT 画面的自然反应，已验收接受）。
- 所有条件和动作均使用 `dmc-core` 通用机制（`CompareOp::In`、`Condition::FieldHasPool`、
  `ActionTemplate::FieldDanmakuPool`、`ActionTemplate::CancelPending`、`cooldown_group`），无方舟硬编码。
- 全部弹幕文案 100% 逐字校验来自 W5a 8 部非留出训练视频（零自编、零留出泄露）。
"""
from __future__ import annotations

import copy
import json
import sys
from pathlib import Path

# 撤退确认框 / 结算 / 开局切屏词表（含 PP-OCRv5 无空格英文变体）
SETTLEMENT_AND_RETREAT_WORDS = [
    "MISSION ACCOMPLISHED",
    "MISSIONACCOMPLISHED",
    "MISSION FAILED",
    "MISSIONFAILED",
    "MISSION RESULTS",
    "MISSIONRESULTS",
    "任务失败",
    "行动失败",
    "作战失败",
    "联系中断",
    "行动结束",
    "行动完成",
    "任务完成",
    "理智返还",
    "是否放弃行动",
    "是否放弃",
    "确认放弃",
    "确定放弃",
    "是否退出",
    "确认退出",
    "确定退出",
    "放弃行动",
    "放弃本次行动",
]

NON_COMBAT_TRANSITION_WORDS = [
    "OPERATION START",
    "OPERATIONSTART",
    "开始行动",
    "开始 行动",
    "快捷编队",
    *SETTLEMENT_AND_RETREAT_WORDS,
]

MISSION_FAILURE_EXCLUDE_WORDS = [
    "理智返还",
    "任务失败",
    "MISSION FAILED",
    "MISSIONFAILED",
    "行动失败",
    "作战失败",
    "联系中断",
]

OPERATOR_ENTITY_COOLDOWN_GROUP = "ak_entity_op"
OPERATOR_ENTITY_GROUP_COOLDOWN_SECS = 10.0
STAGE_ENTITY_COOLDOWN_GROUP = "ak_entity_stage"
STAGE_ENTITY_GROUP_COOLDOWN_SECS = 12.0


def choice(
    text: str,
    weight: float = 1.5,
    mode: str = "scroll",
    color: str = "#FFFFFF",
    font_size: float = 22.0,
    delay_secs: float = 0.0,
) -> dict:
    return {
        "text": text,
        "weight": weight,
        "mode": mode,
        "color": color,
        "font_size": font_size,
        "delay_secs": delay_secs,
    }


# 100% 来自 W5a 8 部非留出训练视频的中性短口语池（不含夸赞词 nb/666/太强了/tql/艺术/好轴）
SHORT_NEUTRAL_OBS = [
    choice("？", 2.0),
    choice("啊？", 1.8),
    choice("稳", 1.9),
    choice("好", 1.7),
    choice("草", 1.6),
    choice("嗯？", 1.6),
    choice("真实", 1.6),
    choice("哈", 1.5),
    choice("您？", 1.4),
    choice("哇", 1.3),
    choice("？？？", 1.3),
]

SHORT_TENSE_MICRO = [
    choice("？", 2.0),
    choice("啊？", 1.9),
    choice("极限", 1.8),
    choice("蓟县", 1.6),
    choice("草", 1.6),
    choice("卧槽", 1.5),
    choice("吓哭了", 1.5),
    choice("稳", 1.5),
    choice("您？", 1.4),
    choice("？？？", 1.4),
]

SHORT_HYPE_PRAISE = [
    choice("好轴", 2.0),
    choice("好轴！", 1.9),
    choice("帅", 2.0),
    choice("帅！", 1.7),
    choice("nb", 1.8),
    choice("666", 1.7),
    choice("太强了", 1.6),
    choice("牛逼", 1.6),
    choice("tql", 1.5),
    choice("厉害", 1.5),
    choice("稳", 1.5),
    choice("好强！", 1.4),
    choice("您", 1.3),
    choice("帅帅帅", 1.2),
]

IN_BATTLE_HUD_GUARD = [
    {"type": "field", "field": "enemy_total", "source": "state", "op": "gt", "value": 0},
    {"type": "field_age", "field": "enemy_total", "min_age_secs": 3.0, "max_stale_secs": 14.0},
]

IN_BATTLE_CALM_GUARD = [
    {"type": "field", "field": "enemy_total", "source": "state", "op": "gt", "value": 0},
    {"type": "field_age", "field": "enemy_total", "min_age_secs": 10.0, "max_stale_secs": 14.0},
]


def field_entity_pool(
    key_field: str,
    pool_namespace: str,
    fallback_choices: list[dict],
    *,
    key_source: str = "state",
    max_key_stale_secs: float | None = 35.0,
    count: int = 1,
    max_count: int | None = None,
    delay_min: float = 0.25,
    delay_max: float = 1.2,
) -> dict:
    tmpl: dict = {
        "kind": "field_danmaku_pool",
        "key_field": key_field,
        "key_source": key_source,
        "pool_namespace": pool_namespace,
        "count": count,
        "delay_min_secs": delay_min,
        "delay_max_secs": delay_max,
        "fallback_choices": fallback_choices,
    }
    if max_key_stale_secs is not None:
        tmpl["max_key_stale_secs"] = max_key_stale_secs
    if max_count is not None:
        tmpl["max_count"] = max_count
    return tmpl


def danmaku_pool(
    choices: list[dict],
    *,
    count: int = 1,
    max_count: int | None = None,
    delay_min: float = 0.35,
    delay_max: float = 1.9,
) -> dict:
    tmpl: dict = {
        "kind": "danmaku_pool",
        "count": count,
        "delay_min_secs": delay_min,
        "delay_max_secs": delay_max,
        "choices": choices,
    }
    if max_count is not None:
        tmpl["max_count"] = max_count
    return tmpl


# R2：选中干员只在选中后 4 秒内算数（面板关闭时运行时会立即清空该字段）
SELECTED_OPERATOR_TTL_SECS = 4.0


def enforce_selected_operator_ttl(rules: list[dict], ttl: float = SELECTED_OPERATOR_TTL_SECS) -> int:
    """凡是从状态里读 selected_operator 的动作/条件，有效期一律压到 ttl 秒。返回改动处数。"""
    changed = 0

    def walk(o):
        nonlocal changed
        if isinstance(o, dict):
            if o.get("key_field") == "selected_operator" and o.get("key_source", "state") == "state":
                if o.get("max_key_stale_secs") != ttl:
                    o["max_key_stale_secs"] = ttl
                    changed += 1
            if o.get("type") == "field_has_pool" and o.get("field") == "selected_operator" and o.get("source", "state") == "state":
                if o.get("max_stale_secs") != ttl:
                    o["max_stale_secs"] = ttl
                    changed += 1
            for v in o.values():
                walk(v)
        elif isinstance(o, list):
            for v in o:
                walk(v)

    walk(rules)
    return changed


def upgrade_rules(existing_rules: list[dict]) -> list[dict]:
    """基于现有 rules.json 升级 W12/W13 规则：实体感知、中性降噪、黑屏截断、无空格英文词表与实体池共享冷却组。"""
    # 先过滤掉先前可能已添加的 W12 新增规则，保持脚本幂等
    w12_new_ids = {
        "ak_battle_blackscreen_cutoff",
        "ak_battle_entity_operator_focus",
        "ak_battle_entity_stage_context",
        "ak_battle_entity_stage_cc_context",
    }
    base_rules = [copy.deepcopy(r) for r in existing_rules if r["id"] not in w12_new_ids]

    updated: list[dict] = []
    for r in base_rules:
        rid = r["id"]

        # === W13 收尾：失败/通关词表补无空格英文变体（保留 ak_battle_mission_failed 里的「放弃行动」） ===
        if rid == "ak_battle_mission_clear":
            r["conditions"] = [
                {
                    "type": "field",
                    "field": "roi_name",
                    "source": "event",
                    "op": "contains_any",
                    "value": ["center_banner", "top_hud"],
                },
                {
                    "type": "rising_edge",
                    "key": "mission_clear",
                    "require_prior_false": False,
                    "condition": {
                        "type": "all",
                        "conditions": [
                            {
                                "type": "not",
                                "condition": {
                                    "type": "field",
                                    "field": "text",
                                    "source": "event",
                                    "op": "contains_any",
                                    "value": list(MISSION_FAILURE_EXCLUDE_WORDS),
                                },
                            },
                            {
                                "type": "any",
                                "conditions": [
                                    {
                                        "type": "field",
                                        "field": "text",
                                        "source": "event",
                                        "op": "contains_any",
                                        "value": [
                                            "MISSION ACCOMPLISHED",
                                            "MISSIONACCOMPLISHED",
                                            "行动完成",
                                            "任务完成",
                                        ],
                                    },
                                    {
                                        "type": "all",
                                        "conditions": [
                                            {
                                                "type": "field",
                                                "field": "text",
                                                "source": "event",
                                                "op": "contains_any",
                                                "value": [
                                                    "MISSION RESULTS",
                                                    "MISSIONRESULTS",
                                                    "行动结束",
                                                ],
                                            },
                                            {
                                                "type": "not",
                                                "condition": {
                                                    "type": "recent_field_count",
                                                    "kind": "ocr_hit",
                                                    "field": "text",
                                                    "op": "contains_any",
                                                    "value": list(MISSION_FAILURE_EXCLUDE_WORDS),
                                                    "within_secs": 300.0,
                                                    "min_count": 1,
                                                },
                                            },
                                        ],
                                    },
                                ],
                            },
                        ],
                    },
                },
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_mission_failed":
            # 保留「放弃行动」不动（W13 明确约定），仅补全无空格英文 MISSIONFAILED 与 任务失败
            r["conditions"] = [
                {
                    "type": "field",
                    "field": "roi_name",
                    "source": "event",
                    "op": "eq",
                    "value": "center_banner",
                },
                {
                    "type": "rising_edge",
                    "key": "mission_failed",
                    "require_prior_false": False,
                    "condition": {
                        "type": "field",
                        "field": "text",
                        "source": "event",
                        "op": "contains_any",
                        "value": [
                            "MISSION FAILED",
                            "MISSIONFAILED",
                            "任务失败",
                            "行动失败",
                            "作战失败",
                            "联系中断",
                            "放弃行动",
                        ],
                    },
                },
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_screen_nuke_flash":
            r["conditions"] = [
                {"type": "field", "field": "enemy_total", "source": "state", "op": "gt", "value": 0},
                {"type": "field_age", "field": "enemy_total", "min_age_secs": 6.0, "max_stale_secs": 10.0},
                {
                    "type": "not",
                    "condition": {
                        "type": "recent_field_count",
                        "kind": "ocr_hit",
                        "field": "text",
                        "op": "contains_any",
                        "value": list(NON_COMBAT_TRANSITION_WORDS),
                        "within_secs": 10.0,
                        "min_count": 1,
                    },
                },
                {"type": "field", "field": "roi_name", "source": "event", "op": "eq", "value": "battlefield"},
                {"type": "field", "field": "diff_ratio", "source": "event", "op": "ge", "value": 0.92},
                {"type": "field", "field": "diff_mad", "source": "event", "op": "ge", "value": 42.0},
                {
                    "type": "recent_field_count",
                    "kind": "roi_change",
                    "field": "diff_ratio",
                    "op": "ge",
                    "value": 0.92,
                    "within_secs": 5.0,
                    "min_count": 2,
                },
            ]
            updated.append(r)
            continue

        # === A. 平淡/常规事件：改为实体优先 + 中性口语（或静默），彻底移除泛化夸赞 ===
        if rid == "ak_battle_skill_panel_active":
            # W10 §4.3 #2 + W04/P11 根因：静态查看干员技能面板时禁止刷 nb/太强了/tql；
            # 若识别到有梗池的干员则由 ak_battle_entity_operator_focus 接管，否则静默不发！
            r["enabled"] = False
            r["description"] = "W12 已由实体感知规则 ak_battle_entity_operator_focus 接管：无实体梗池时查看静态技能面板保持静默，不刷泛赞"
            updated.append(r)
            continue

        if rid == "ak_battle_operator_deploy":
            r["description"] = "战斗中常规部署（W12：有选中干员梗池时优先抽该干员真弹幕，否则仅用克制中性口语，不刷夸赞）"
            r["tags"] = ["battle_general", "gentle_neutral", "entity_aware", "deploy"]
            r["conditions"] = [
                *IN_BATTLE_CALM_GUARD,
                {"type": "field_delta", "field": "deploy_limit", "max_delta": -1.0},
            ]
            r["probability"] = 0.55
            r["cooldown_secs"] = 30.0
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("此面向敌", 2.0),
                        choice("好位置", 1.8),
                        choice("好位置！", 1.6),
                        choice("陌生的位置", 1.6),
                        choice("未曾设想的道路", 1.4),
                        choice("别急，有轴", 1.6),
                    ],
                    max_key_stale_secs=35.0,
                    count=1,
                    max_count=2,
                    delay_min=0.25,
                    delay_max=1.3,
                ),
                danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=2, delay_min=0.4, delay_max=1.8),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_operator_retreat_swap":
            r["description"] = "战斗中单人撤退换防（W12：优先抽刚选中干员梗池，否则仅中性观察，去掉泛赞与快活错配）"
            r["tags"] = ["battle_general", "gentle_neutral", "entity_aware", "deploy"]
            r["probability"] = 0.55
            r["cooldown_secs"] = 28.0
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("别急，有轴", 1.9),
                        choice("这也有轴？", 1.7),
                        choice("学不了", 1.6),
                        choice("看着办轴", 1.5),
                        choice("逐帧学习", 1.5),
                    ],
                    max_key_stale_secs=35.0,
                    count=1,
                    max_count=2,
                    delay_min=0.25,
                    delay_max=1.2,
                ),
                danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=2, delay_min=0.45, delay_max=1.9),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_small_wave_clear":
            r["description"] = "小波次推进（W12：优先抽选中干员或关卡梗池，不再在平淡清杂期刷夸赞或“怪怎么死的”）"
            r["tags"] = ["battle_general", "gentle_neutral", "entity_aware", "wave"]
            r["probability"] = 0.5
            r["cooldown_secs"] = 28.0
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("初见端倪", 1.8),
                        choice("暴风雨前的宁静", 1.6),
                        choice("略知一二", 1.6),
                        choice("别急，有轴", 1.7),
                        choice("目前不知道怎么赢", 1.5),
                    ],
                    max_key_stale_secs=40.0,
                    count=1,
                    delay_min=0.25,
                    delay_max=1.1,
                ),
                danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=2, delay_min=0.4, delay_max=1.8),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_dp_rhythm":
            r["description"] = "费用支出节奏（W12：大费下人优先触发选中干员梗池，否则极轻度中性观察，禁止夸赞）"
            r["tags"] = ["battle_general", "gentle_neutral", "entity_aware", "dp"]
            r["conditions"] = [
                *IN_BATTLE_CALM_GUARD,
                {
                    "type": "any",
                    "conditions": [
                        {"type": "field_delta", "field": "dp_cost", "max_delta": -10.0},
                        {
                            "type": "threshold_levels",
                            "field": "dp_cost",
                            "direction": "above",
                            "levels": [40.0, 65.0],
                        },
                    ],
                },
            ]
            r["probability"] = 0.5
            r["cooldown_secs"] = 30.0
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("目前不知道怎么赢", 1.8),
                        choice("暂时不知道怎么赢", 1.5),
                        choice("游戏开始", 1.7),
                        choice("正片开始", 1.6),
                        choice("初见端倪", 1.6),
                    ],
                    max_key_stale_secs=35.0,
                    count=1,
                    delay_min=0.25,
                    delay_max=1.1,
                ),
                danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=2, delay_min=0.45, delay_max=1.8),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_redeploy_single":
            r["description"] = "单干员进入再部署（W12：去掉生搬硬套的“快活”梗，优先抽选中干员梗池或中性微操观察）"
            r["tags"] = ["battle_general", "gentle_neutral", "entity_aware", "redeploy"]
            r["probability"] = 0.45
            r["cooldown_secs"] = 32.0
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("动帧格了", 1.8),
                        choice("别急，有轴", 1.7),
                        choice("逐帧学习", 1.6),
                        choice("看着办轴", 1.5),
                        choice("这也有轴？", 1.5),
                    ],
                    max_key_stale_secs=35.0,
                    count=1,
                    delay_min=0.25,
                    delay_max=1.1,
                ),
                danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=2, delay_min=0.4, delay_max=1.8),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_redeploy_carousel":
            r["description"] = "多人同时再部署高压轮转（W12：去除非快活体系违和的“快活”梗，优先实体池 + 极限调度）"
            r["tags"] = ["battle_general", "hud_threshold", "entity_aware"]
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("极限调度！！！！！！", 2.0, "scroll", "#FFD700"),
                        choice("太极限了", 1.9),
                        choice("动帧格了", 1.8),
                        choice("别急，有轴", 1.7),
                        choice("这手操无敌了", 1.6),
                    ],
                    max_key_stale_secs=35.0,
                    count=1,
                    delay_min=0.2,
                    delay_max=0.9,
                ),
                danmaku_pool(SHORT_TENSE_MICRO, count=2, max_count=4, delay_min=0.3, delay_max=2.1),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_wave_milestone":
            r["description"] = "战局中盘波次推进节点（W12：优先抽当前关卡梗池，并用中性紧张口语替代通用夸赞）"
            r["tags"] = ["battle_general", "gentle_neutral", "entity_aware", "wave"]
            r["actions"] = [
                field_entity_pool(
                    "stage_code",
                    "stage",
                    [
                        choice("正片开始", 1.9),
                        choice("暴风雨前的宁静", 1.7),
                        choice("进度条吓人", 1.7),
                        choice("目前不知道怎么赢", 1.7),
                        choice("初见端倪", 1.6),
                    ],
                    max_key_stale_secs=None,
                    count=1,
                    delay_min=0.25,
                    delay_max=1.0,
                ),
                danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=2, delay_min=0.4, delay_max=1.9),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_action_flurry":
            r["description"] = "战区剧烈激战波动（W12/W13：非黑屏、仍有剩余敌人且近 10 秒无撤退确认框/结算/开局切屏词时优先抽选中干员梗池 + 紧张微操口语）"
            r["tags"] = ["battle_general", "entity_aware", "roi_change"]
            r["conditions"] = [
                {"type": "not", "condition": {"type": "field", "field": "is_black", "source": "state", "op": "eq", "value": True}},
                {"type": "field", "field": "enemy_total", "source": "state", "op": "gt", "value": 0},
                {"type": "field", "field": "enemy_remaining", "source": "state", "op": "gt", "value": 0},
                {"type": "field_age", "field": "enemy_total", "min_age_secs": 8.0, "max_stale_secs": 10.0},
                {
                    "type": "not",
                    "condition": {
                        "type": "recent_field_count",
                        "kind": "ocr_hit",
                        "field": "text",
                        "op": "contains_any",
                        "value": list(NON_COMBAT_TRANSITION_WORDS),
                        "within_secs": 10.0,
                        "min_count": 1,
                    },
                },
                {"type": "field", "field": "roi_name", "source": "event", "op": "eq", "value": "battlefield"},
                {"type": "field", "field": "diff_ratio", "source": "event", "op": "ge", "value": 0.58},
                {"type": "field", "field": "diff_mad", "source": "event", "op": "ge", "value": 24.0},
                {
                    "type": "recent_field_count",
                    "kind": "roi_change",
                    "field": "diff_ratio",
                    "op": "ge",
                    "value": 0.58,
                    "within_secs": 4.0,
                    "min_count": 2,
                },
            ]
            r["probability"] = 0.65
            r["cooldown_secs"] = 28.0
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("太极限了", 1.8),
                        choice("前方高能预警", 1.7),
                        choice("发生什么事了", 1.6),
                        choice("还有高手？", 1.6),
                        choice("动帧格了", 1.5),
                    ],
                    max_key_stale_secs=35.0,
                    count=1,
                    delay_min=0.25,
                    delay_max=1.0,
                ),
                danmaku_pool(SHORT_TENSE_MICRO, count=2, max_count=3, delay_min=0.35, delay_max=2.0),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_skill_manual_burst":
            r["description"] = "中后期手动爆发技待命（W12：优先抽当前选中干员梗池，静止面板不再刷通用夸赞）"
            r["tags"] = ["battle_general", "edge_state", "entity_aware"]
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("拐来！", 1.9, "scroll", "#FFD700"),
                        choice("我好像知道要发生什么了", 1.7),
                        choice("马萨卡？！", 1.6),
                        choice("正片开始", 1.5),
                    ],
                    max_key_stale_secs=15.0,
                    count=1,
                    max_count=2,
                    delay_min=0.25,
                    delay_max=1.1,
                ),
                danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=2, delay_min=0.4, delay_max=1.7),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_skill_cc_control":
            r["description"] = "强控永控链（W12：优先抽当前选中干员梗池 + 永控短梗，避免静止看说明刷泛赞）"
            r["tags"] = ["battle_general", "edge_state", "entity_aware"]
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("全是控制", 2.0, "scroll", "#66F0FF"),
                        choice("永控成立！", 1.9, "scroll", "#FFD700"),
                        choice("强杀转永控", 1.7),
                        choice("卡上了（bushi）", 1.8),
                        choice("永控魔术，启动", 1.5),
                    ],
                    max_key_stale_secs=15.0,
                    count=1,
                    max_count=2,
                    delay_min=0.25,
                    delay_max=1.2,
                ),
                danmaku_pool(SHORT_TENSE_MICRO, count=1, max_count=3, delay_min=0.35, delay_max=1.9),
            ]
            updated.append(r)
            continue

        # === B. 高压 / 连杀时刻：保留夸赞合唱，但同时优先融合当前选中干员梗池 ===
        if rid == "ak_battle_multi_kill_nuke":
            r["description"] = "一波清屏连杀爆发（delta >= 3，W12：高压连杀保留夸赞并优先带出当前选中干员梗）"
            r["tags"] = ["battle_general", "hud_delta", "entity_aware", "hype"]
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("这伤害对吗？", 2.0, "scroll", "#FFD700"),
                        choice("这伤害好逆天", 1.8),
                        choice("战斗，爽！", 1.9, "scroll", "#69F0AE"),
                        choice("好轴！！！", 1.7),
                    ],
                    max_key_stale_secs=40.0,
                    count=1,
                    delay_min=0.2,
                    delay_max=0.85,
                ),
                danmaku_pool(SHORT_HYPE_PRAISE, count=3, max_count=5, delay_min=0.25, delay_max=2.2),
            ]
            updated.append(r)
            continue

        if rid == "ak_battle_deploy_cap_full":
            r["description"] = "阵容展开就位（W12：常规铺满改中性站位观察 + 实体优先，不刷夸赞）"
            r["tags"] = ["battle_general", "gentle_neutral", "entity_aware", "hud_threshold"]
            r["actions"] = [
                field_entity_pool(
                    "selected_operator",
                    "operator",
                    [
                        choice("基地车展开", 2.0, "scroll", "#69F0AE"),
                        choice("此面向敌", 1.8),
                        choice("好位置！", 1.7),
                        choice("陌生的位置", 1.5),
                    ],
                    max_key_stale_secs=35.0,
                    count=1,
                    delay_min=0.25,
                    delay_max=1.0,
                ),
                danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=2, delay_min=0.4, delay_max=1.8),
            ]
            updated.append(r)
            continue

        updated.append(r)

    # =========================================================================
    # C. W12 新增通用能力规则（全部不触碰 W11 保护规则）
    # =========================================================================

    # 1. 通关/转场黑屏延迟尾段截断（通用 screen_state -> CancelPending，不改 ak_battle_mission_clear！）
    updated.append({
        "id": "ak_battle_blackscreen_cutoff",
        "name": "黑屏渐隐延迟尾段截断",
        "description": "检测到画面转入黑屏（screen_state.is_black == true）时立即截断尚未发出的延迟弹幕尾段，避免通关后黑屏继续冒字",
        "tags": ["battle_general", "control", "blackout"],
        "provenance": {
            "videos": ["BV1MioEYnEZh", "BV1i5411L7QL"],
            "segments": ["W10 END-W10 第 4.3 节：通关后画面黑屏截断延迟尾段"],
            "rationale": "通用 CancelPending 控制规则，不修改 ak_battle_mission_clear 本体即可在黑屏瞬间截断尾段。",
        },
        "game": "arknights",
        "event_kinds": ["screen_state"],
        "conditions": [
            {"type": "field", "field": "is_black", "source": "event", "op": "eq", "value": True},
        ],
        "probability": 1.0,
        "cooldown_secs": 1.0,
        "priority": 99,
        "enabled": True,
        "seed_on_first_feed": False,
        "actions": [
            {
                "kind": "cancel_pending",
                "delay_secs": 0.0,
                # R2：黑屏时连正在飘的弹幕一起清掉，不让它飘过整个黑屏
                "clear_on_screen": True,
            }
        ],
    })

    # 2. 选中干员实体感知规则（条件：FieldHasPool + 战斗中，按 selected_operator 窗口去重防刷屏）
    updated.append({
        "id": "ak_battle_entity_operator_focus",
        "name": "选中干员实体梗触发",
        "description": "左侧干员面板识别出选中干员且该干员在实体梗池中有足够真实语料时，优先抽取该干员真实弹幕并配以极克制中性短词",
        "tags": ["battle_general", "entity_aware", "operator"],
        "provenance": {
            "videos": ["BV1MioEYnEZh", "BV1i5411L7QL", "BV1qyYpz4EuY", "BV1kUT16QErP", "BV1Uy411e7vG"],
            "segments": ["W12 左侧局部面板 OCR -> selected_operator -> FieldDanmakuPool(namespace=operator)"],
            "rationale": "补齐 W10 实体盲区：选中干员时不再对着静态面板刷 nb/666，而是精准放出该干员真实玩家弹幕。",
        },
        "game": "arknights",
        "event_kinds": ["ocr_hud"],
        "conditions": [
            {"type": "field", "field": "enemy_total", "source": "state", "op": "gt", "value": 0},
            {"type": "field", "field": "selected_operator", "source": "event", "op": "exists"},
            {
                "type": "field_has_pool",
                "field": "selected_operator",
                "source": "event",
                "pool_namespace": "operator",
            },
        ],
        "probability": 1.0,
        "cooldown_secs": 8.0,
        "dedup": {"type": "window", "secs": 42.0, "key_field": "selected_operator"},
        "priority": 77,
        "exclusive": False,
        "enabled": True,
        "seed_on_first_feed": False,
        "actions": [
            field_entity_pool(
                "selected_operator",
                "operator",
                [],
                key_source="event",
                max_key_stale_secs=None,
                count=1,
                max_count=2,
                delay_min=0.35,
                delay_max=1.8,
            ),
            danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=1, delay_min=0.7, delay_max=2.1),
        ],
        "cooldown_group": OPERATOR_ENTITY_COOLDOWN_GROUP,
        "group_cooldown_secs": OPERATOR_ENTITY_GROUP_COOLDOWN_SECS,
    })

    # 3. 关卡实体感知规则（W13：仅允许开局与前期 enemy_progress < 0.3 触发，禁止在结算页或黑屏补发）
    updated.append({
        "id": "ak_battle_entity_stage_context",
        "name": "关卡实体梗触发（开局/前期）",
        "description": "当状态字段 stage_code 属于已建池关卡集合且处于战斗开局/前期（非黑屏、enemy_remaining > 0、enemy_progress < 0.3、近 15s 无结算/撤退词）时，优先从该关卡真实梗池抽取弹幕",
        "tags": ["battle_general", "entity_aware", "stage"],
        "provenance": {
            "videos": ["BV1i5411L7QL", "BV1MioEYnEZh"],
            "segments": ["W12/W13 开局/前期关卡号 OCR -> stage_code -> CompareOp::In + FieldDanmakuPool(namespace=stage)"],
            "rationale": "用通用状态集合匹配与命名池在开局/前期识别到 JT8-3 / H15-4 等经典关卡时补充关卡机制相关真实弹幕，并避免结算页看到 OPERATION xx 补发或拖入尾黑屏。",
        },
        "game": "arknights",
        "event_kinds": ["ocr_hud"],
        "conditions": [
            {"type": "not", "condition": {"type": "field", "field": "is_black", "source": "state", "op": "eq", "value": True}},
            {"type": "field", "field": "enemy_total", "source": "state", "op": "gt", "value": 0},
            {"type": "field", "field": "enemy_remaining", "source": "state", "op": "gt", "value": 0},
            {"type": "field", "field": "enemy_progress", "source": "state", "op": "lt", "value": 0.3},
            {"type": "field_age", "field": "enemy_total", "max_stale_secs": 20.0},
            {
                "type": "not",
                "condition": {
                    "type": "recent_field_count",
                    "kind": "ocr_hit",
                    "field": "text",
                    "op": "contains_any",
                    "value": list(SETTLEMENT_AND_RETREAT_WORDS),
                    "within_secs": 15.0,
                    "min_count": 1,
                },
            },
            {
                "type": "field",
                "field": "stage_code",
                "source": "state",
                "op": "in",
                "value": ["JT8-3", "H15-4", "ISW-DF"],
            },
            {
                "type": "field_has_pool",
                "field": "stage_code",
                "source": "state",
                "pool_namespace": "stage",
            },
        ],
        "probability": 1.0,
        "cooldown_secs": 60.0,
        "cooldown_group": STAGE_ENTITY_COOLDOWN_GROUP,
        "group_cooldown_secs": STAGE_ENTITY_GROUP_COOLDOWN_SECS,
        "dedup": {"type": "window", "secs": 120.0, "key_field": "stage_code"},
        "priority": 71,
        "enabled": True,
        "seed_on_first_feed": False,
        "actions": [
            field_entity_pool(
                "stage_code",
                "stage",
                [],
                key_source="state",
                max_key_stale_secs=None,
                count=1,
                max_count=2,
                delay_min=0.4,
                delay_max=2.0,
            ),
            danmaku_pool(SHORT_NEUTRAL_OBS, count=1, max_count=1, delay_min=0.8, delay_max=2.2),
        ],
    })

    # === W13 统一共享冷却组：所有共用同一实体梗池（operator / stage）的规则强制归入对应冷却组 ===
    for r in updated:
        if not r.get("enabled", True):
            continue
        namespaces = {
            a.get("pool_namespace")
            for a in r.get("actions", [])
            if a.get("kind") == "field_danmaku_pool" and a.get("pool_namespace")
        }
        if "operator" in namespaces:
            r["cooldown_group"] = OPERATOR_ENTITY_COOLDOWN_GROUP
            r["group_cooldown_secs"] = OPERATOR_ENTITY_GROUP_COOLDOWN_SECS
        elif "stage" in namespaces:
            r["cooldown_group"] = STAGE_ENTITY_COOLDOWN_GROUP
            r["group_cooldown_secs"] = STAGE_ENTITY_GROUP_COOLDOWN_SECS

    enforce_selected_operator_ttl(updated)
    return updated


def verify_verbatim_against_train(rules: list[dict], train_dm_dir: Path) -> int:
    vocab: set[str] = set()
    for p in sorted(train_dm_dir.glob("*/p1.danmaku.jsonl")):
        for line in p.read_text(encoding="utf-8").splitlines():
            s = line.strip()
            if not s:
                continue
            txt = str(json.loads(s).get("content") or "").strip()
            if txt:
                vocab.add(txt)

    missing: list[tuple[str, str]] = []
    checked = 0
    for r in rules:
        for a in r.get("actions", []):
            if a.get("kind") == "danmaku_pool":
                for c in a.get("choices", []):
                    checked += 1
                    if c["text"] not in vocab:
                        missing.append((r["id"], c["text"]))
            elif a.get("kind") == "field_danmaku_pool":
                for c in a.get("fallback_choices", []):
                    checked += 1
                    if c["text"] not in vocab:
                        missing.append((r["id"], c["text"]))
    if missing:
        raise AssertionError(f"Non-verbatim rule texts found: {missing}")
    return checked


def main() -> int:
    repo = Path(__file__).resolve().parents[2]
    rules_path = repo / "examples" / "formulaic-arknights" / "rules.json"
    manifest_path = repo / "examples" / "formulaic-arknights" / "manifest.json"
    train_dm_dir = Path("data/train_danmaku")

    existing = json.loads(rules_path.read_text(encoding="utf-8"))
    upgraded = upgrade_rules(existing)
    if train_dm_dir.exists():
        checked = verify_verbatim_against_train(upgraded, train_dm_dir)
        print(f"[OK] 100% verbatim check passed: {checked} inline choices across {len(upgraded)} rules.")
    rules_path.write_text(json.dumps(upgraded, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest.setdefault("tracks", {})["pools"] = "entity_pools.sample.json"
    manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"[OK] Updated {rules_path} ({len(upgraded)} rules) and {manifest_path} (tracks.pools=entity_pools.sample.json)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
