# 示例：原创短剧情《末班车》

一个能直接跑的小内容包，文字全部原创，不含视频、音频和网站弹幕原文。

- `manifest.json`：包信息。
- `fixed_danmaku.jsonl`：剧情弹幕轨。每条记「第几句台词」和「这句出现后多少秒」，播放时跟着台词走。
- `rules.json`：三条公式化规则：开战打气、失败吐槽（带第几次失败）、通关庆祝。
- `demo-events.jsonl`：一段事件脚本，模拟游戏依次报告 6 句台词、开战、失败两次、通关。

试一下：

```powershell
dmc inspect-pack examples\demo-original-story
# 只打印会触发什么，不开窗口
dmc replay examples\demo-original-story\demo-events.jsonl --pack examples\demo-original-story --dry-run
# 真的在屏幕上放出来（透明覆盖层，鼠标点击会穿透）
dmc replay examples\demo-original-story\demo-events.jsonl --pack examples\demo-original-story
```

想发给别人用，见 `examples/bucket-template/`。
