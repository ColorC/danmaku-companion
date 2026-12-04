# 弹幕伴玩内容源模板

把这个目录整个复制出去，就是一个可以直接用的「源」（内容库索引仓库）。不需要服务器：放到任何 Git 托管平台上，别人订阅仓库地址就能搜索、安装里面的内容包。

```text
bucket.json                 源的基本信息和包列表
known_sources.json          （可选）你推荐的其他源
packs/<游戏>/<包id>.json     每个内容包一份索引：文件列表、大小、SHA-256、下载地址
data/<包id>/...             小文件直接放这里（规则、剧情弹幕、小图）
.gitattributes              防止 Windows 的 Git 改换行符导致哈希对不上
```

里面已经放了一个原创示例包 `demo-original-story`。

## 用法

1. 复制本目录，改 `bucket.json` 里的名字、介绍、维护者。
2. 加自己的包：
   ```powershell
   dmc pack publish <你的包目录> --out .\publish-out --repo 你的用户名/你的仓库名 --stage-files
   ```
   把 `publish-out\packs\...` 拷到 `packs\`，把 `publish-out\data\<包id>\` 拷到 `data\`，再把新索引的路径加进 `bucket.json` 的 `packs`。
   大音频不要进 Git，按 `publish-out\UPLOAD_STEPS.md` 传到仓库的 Releases。
3. `git init`、提交、推到你的仓库。
4. 别人这样用：
   ```powershell
   dmc source add 你的源 https://github.com/你的用户名/你的仓库名.git
   dmc pack search
   dmc pack install demo-original-story
   ```

示例包索引里的下载地址用的是占位仓库 `your-name/my-dmc-bucket`。通过 `git` 订阅时客户端直接从仓库里取 `data/` 下的文件，不依赖这些地址；想让没装 git 的人也能用，重新跑一次 `dmc pack publish --repo 你的仓库` 生成真实地址。

本地先试：

```powershell
git init my-bucket; Copy-Item -Recurse examples\bucket-template\* my-bucket\; Copy-Item examples\bucket-template\.gitattributes my-bucket\
cd my-bucket; git add -A; git commit -m init; cd ..
dmc --data-dir $env:TEMP\dmc-try source add mine .\my-bucket
dmc --data-dir $env:TEMP\dmc-try pack install demo-original-story
```

更多说明见仓库里的 `docs/create-your-own-source.md`。
