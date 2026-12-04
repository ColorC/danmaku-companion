# P6 无服务器内容分发方案深度对比调研（Q7）

> 调研日期：2026-12-03。所有仓库许可、Rust Crate 状态与 2025–2026 平台配额/国内网盘现状均已核实。核心约束来自业主原话：**「我不想建立服务器，但是我希望别人可以有一个库来体验最新的各个剧情的资源，公式化弹幕倒是可以直接上传」**。

---

## 一、内容包的天然分层（决定分发选型）

| 层级 | 典型内容 | 单包体积 | 更新频率 | 核心分发诉求 |
|---|---|---|---|---|
| **Tier 1（轻量文本包）** | 源索引清单、公式化弹幕规则 JSON、固定剧情弹幕 JSONL、少量小表情 PNG | **5 KB – 3 MB** | 高（社区随时提 PR 增补） | 零成本、Git 审查与增量更新、国内免代理秒开、支持 PR 直传 |
| **Tier 2（重媒体包）** | 剧情 AI 台词配音包（Opus/OGG）、触发音效/BGM、高清动图包 | **15 MB – 500 MB** | 中低（按版本/章节发布） | 冷门旧章节永不死链、单文件上限宽松、可多镜像容灾与哈希校验 |

---

## 二、四大无服务器分发路线全面对比

### 2.1 方案一：Scoop Bucket / Homebrew Tap 式 Git 源 + 静态对象托管（★ 首选）

#### 参考项目与可借机制
1. **`ScoopInstaller/Scoop`**（https://github.com/ScoopInstaller/Scoop ，许可：`Unlicense OR MIT`，24.8k★）与 **`ScoopInstaller/Main`**（https://github.com/ScoopInstaller/Main ，许可：`Unlicense`）：
   - **具体机制**：`lib/buckets.ps1` 维护已知源清单（`buckets.json`）；每个源就是一个普通 Git 仓库，`bucket/<name>.json` 为纯声明式 JSON 清单（核查 `bucket/ripgrep.json`：`version`、`description`、`license`、`url`、`hash` SHA-256、`autoupdate`）。
   - **Rust 适配性**：**极适合**。纯 JSON 清单直接反序列化为 `dmc-pack` 的 `serde` 结构体，零任意代码执行风险，普通 HTTP（`reqwest`）即可拉索引，**终端用户不需要安装 `git`**。
2. **`Homebrew/brew`**（https://github.com/Homebrew/brew ，许可：`BSD-2-Clause`，50.5k★）：
   - **具体机制**：`Library/Homebrew/tap.rb` 约定 `<owner>/homebrew-<tap>` 命名映射；但配方 `Formula/*.rb` 是**可执行 Ruby DSL**。
   - **Rust 适配性**：**仅借“命名源/多源订阅”概念，不借 Ruby 配方格式**（Rust 无法安全求值 Ruby DSL）。

#### 2025–2026 免费托管与国内可达性实况

| 托管渠道 | 配额与单文件限制 (2025–2026) | 费用 | 中国大陆可达性 | 冷门文件存活 | 适用层级 |
|---|---|---|---|---|---|
| **GitHub Repo + Raw / jsDelivr** | 仓库软上限 ~1–5 GB；jsDelivr 单文件 ~20–50 MB、包上限 ~150 MB | 免费 | `raw.githubusercontent.com` 常被阻断；**`cdn.jsdelivr.net/gh/...`** 与社区镜像站可用度高得多 | 永久 | **★ Tier 1 主承载**（索引 + 规则 + 剧情弹幕 JSONL 直接进 Git） |
| **GitHub Releases** | **单文件上限 2 GiB**，单 Release 最多 1000 附件，**官方无总容量与下载流量硬限制** | 免费 | 直连 `objects.githubusercontent.com` 国内较慢/不稳定；通过可配镜像前缀（`gh-proxy` 等）或用户代理可流畅下载 | 永久（无需做种） | **★ Tier 2 主承载**（配音/音效 `.tar.zst` / `.zip` 附件） |
| **GitHub Pages** | 站点上限 1 GB，月流量软上限 100 GB | 免费 | 视运营商间歇波动 | 永久 | 可选静态目录页 |
| **Git LFS（GitHub 免费版）** | **仅 1 GiB 存储 + 1 GiB/月流量**，超额立即硬封锁至月底 | 超额即断 | 同 GitHub | 极易被少量用户下爆 | **❌ 严禁使用**（`plan.md` 提到的 LFS 路线不可行） |
| **Cloudflare R2** | 免费档 **10 GB 存储、$0 出口流量费**（需绑信用卡激活） | 免费≤10 GB | 全球节点国内高延迟/偶发丢包，可作第二镜像 | 永久 | Tier 2 可选作者镜像 |
| **Gitee / CNB (`cnb.cool`) / Codeberg** | Gitee 对公开仓库容量严控且 **Releases 需人工合规审核**（压缩包常被隐藏）；Codeberg 严限非开源大二进制 | 免费 | Gitee / CNB 国内极快；Codeberg 较慢 | Gitee 有审核下架风险 | **仅镜像 Tier 1 纯文本 Git 索引与小包**，不传大二进制 |

---

### 2.2 方案二：BitTorrent / Magnet（DHT 无中心 Tracker P2P）

- **Rust 生态核查**：
  - **`ikatson/rqbit` (`librqbit` v9.1.0)** — https://github.com/ikatson/rqbit （许可：`Apache-2.0`，2033★，2026-11 活跃）。核心实现在 `crates/librqbit/src/{session.rs, dht_utils.rs, peer_connection.rs}` 与 `crates/dht/`、`crates/upnp/`、`librqbit-utp`，是成熟的纯 Rust 异步 BT 引擎。
  - **`ttlajus/lava_torrent`** — https://github.com/ttlajus/lava_torrent （许可：`Apache-2.0`，38★，2023-05 停更），仅做 bencode/`.torrent` 编解码，无网络传输。
- **为什么不适合作为主传输渠道**：
  1. **致命冷启动 / 死种问题**：非热门章节（例如半年前的某期方舟活动剧情 AI 配音包）一旦早期下载者关闭 `dmc.exe`，做种数迅速归零；没有中心 Seedbox 就永久下不动。
  2. **国内网络环境严苛**：家宽普遍处于 IPv4 CGNAT/对称 NAT，校园网与公司网普遍限速/封锁 UDP DHT 与 BT 流量。
  3. **客户端体积膨胀**：拉入 `librqbit` 全套 DHT/uTP/UPnP/Tracker 栈会显著增加轻量覆盖层插件的体积与后台连接复杂度。
- **适用定位**：**不作主方案**；仅可在清单的 `mirrors[]` 中预留可选 `"type": "magnet"` 字段（或搭配 BEP-19 WebSeed），由热心用户或外置下载器加速热门大包，**核心存活仍靠 HTTP/Releases**。

---

### 2.3 方案三：IPFS（Kubo）与 Iroh（内容寻址 P2P）

- **`ipfs/kubo`** — https://github.com/ipfs/kubo （许可：`MIT OR Apache-2.0`，17.1k★，Go 语言，2026-12 活跃）：
  - Go 编写无法直接嵌入 Rust；存在**「无服务器悖论」**——不付费买 Pinning 服务（Pinata/Filebase）或自建常驻节点，内容很快从网络垃圾回收消失；且 Cloudflare 已关闭公共 `cloudflare-ipfs.com` 网关，`ipfs.io` / `dweb.link` 在中国大陆受 SNI 阻断/严重限速。→ **❌ 不适用**。
- **`n0-computer/iroh` + `n0-computer/iroh-blobs`** — https://github.com/n0-computer/iroh （许可：`MIT OR Apache-2.0`，13174★，Rust，2026-12 活跃）：
  - **具体机制**：基于 QUIC（`noq`）按 Ed25519 公钥拨号 + UDP 打洞 + 中继回落；`iroh-blobs` 用 **BLAKE3 验证流**传输字节序列（`HashSeq`）。
  - **局限**：Iroh 本质是**点对点实时直传协议**，没有任何无服务器持久化存储——发送方离线就下不到；且国内打洞失败后回落海外公共 Relay 延迟高、易受阻断。
  - **适用定位**：**❌ 不适用于公共内容库分发**；仅适合未来可选的「好友在线直传一个包」点对点小功能。

---

### 2.4 方案四：国内网盘（123 / 蓝奏 / 夸克 / 百度）与 AList / OpenList

- **2025–2026 生态剧变（`AList` → `OpenList`）**：
  - 2025 年 6 月原 `AlistGo/alist`（AGPL-3.0）易主商业化引发社区分叉出 **`OpenListTeam/OpenList`**（https://github.com/OpenListTeam/OpenList ，许可：`AGPL-3.0`，25988★，Go 语言，2026-12 活跃），内置 `drivers/{123_share, lanzou, quark_uc, baidu_netdisk, github_releases, cnb_releases}`。
  - **不可嵌入**：Go 编写 + **AGPL-3.0 强传染** + 定位是**自建服务端程序**（与「不建服务器」矛盾）。
- **2025–2026 主流国内网盘自动化直链现状（已核实）**：
  - **123 云盘**：已取消游客免登录下载并取消非会员默认免费月流量（需登录领券或付费），`OpenList/drivers/123_share` 亦要求 Token → **客户端无人值守直连已失效**。
  - **蓝奏云**：外链不限速且多数仍免登录，但**单文件硬上限 100 MB**（大配音包须分卷），且外链域名与 JS 签名频繁轮换、分享 Cookie ~15 天失效 → **不适合写死在 Rust 里自动解析，适合人工浏览器点开下载**。
  - **夸克 / 百度网盘**：强制登录+转存、非 VIP 极度限速、滑块验证码频发 → **彻底不适合客户端自动下载**。
- **适用定位**：**仅作为「手动导入镜像兜底」**——在清单 JSON 中记录 `manual_mirrors`（分享链接 + 提取码 + 预期 `sha256`），国内无代理用户在浏览器手动下完压缩包后拖入 `dmc.exe`，由 `dmc-pack` 验完哈希一键解包安装。

---

## 三、综合对比与 `dmc-pack` 推荐架构

| 维度 | Scoop 式 Git 索引 + Releases/jsDelivr | BitTorrent (`librqbit`) | IPFS / Iroh | 国内网盘 (手下导入) |
|---|---|---|---|---|
| 真正零服务器 | **是** | 是（但需活种） | 否（IPFS 需 Pin / Iroh 需在线） | 是 |
| 冷门旧包存活 | **永久** | 差（极易死种） | 差（无 Pin 即丢） | 中（外链可能和谐/过期） |
| 中国大陆体验 | **好（Tier 1 走 jsDelivr/Gitee；Tier 2 配镜像前缀）** | 差（CGNAT/校园网封锁） | 差（公共网关/Relay 被阻断） | 好（但大文件需登录/限速） |
| 社区提交与审核 | **极佳（GitHub PR + Actions 自动校验格式与哈希）** | 差 | 差 | 差 |
| Rust 客户端复杂度 | **极低（`reqwest` + `serde_json` + `sha2`/`blake3` + `zip`/`zstd`）** | 高 | 中高 | 极低（仅拖入验哈希） |

### 推荐的 `dmc-pack` 双层源协议（洁净室借鉴 Scoop Bucket）
1. **源仓库结构**：每个源为一个 Git 仓库，根放 `bucket.json`，下分 `packs/<game>/<pack_id>.json`。
2. **清单字段（纯声明式 JSON）**：
   - `id`, `game`, `kind` (`story_fixed` | `formula_rules` | `voice_pack` | `sfx_pack`), `version`, `source_videos[]`, `license`, `sha256` / `blake3`, `size_bytes`；
   - `mirrors[]`：按优先级排列的直链数组（Tier 1 走 `jsDelivr` / `GitHub Raw` / `Gitee/CNB` 镜像；Tier 2 走 `GitHub Releases` + 可配反代前缀 + 可选作者 `R2` 链接）；
   - `manual_mirrors[]`（可选）：蓝奏/夸克/百度分享链接与提取码，供无代理用户手动下载后拖入客户端验哈希安装。
3. **客户端安全与完整性**：不执行任何源内脚本；所有下载文件落地前强制流式校验 `sha256` / `blake3`，校验通过才原子替换进本地包目录。
