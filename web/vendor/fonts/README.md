# 终端字体

| 文件 | 来源 | 许可证 | 大小 |
|---|---|---|---|
| `JetBrainsMono-Regular.woff2` | JetBrains Mono v2.304，完整字体 | SIL OFL 1.1（`OFL.txt`） | 约 82 KB |
| `JetBrainsMonoNerdFontMono.woff2` | JetBrainsMono Nerd Font Mono v3.4.0，完整字体 | SIL OFL 1.1（`LICENSE.NerdFonts.txt`） | 约 975 KB |
| `JuliaMono-Regular.woff2` | JuliaMono，完整字体 | SIL OFL 1.1（`LICENSE.JuliaMono.txt`） | 约 995 KB |

## 为什么有三套

xterm.js 6 的 DOM 渲染器按主字体测量单元格宽度。JetBrains Mono 覆盖方框线、
方块、箭头以及常用的数学和技术符号，但 Nerd Font 图标和少数标准符号仍缺。
缺字时如果由系统字体补，字形宽度经常不是一格，右边会被下一格背景或行尾裁掉。

三套字体按顺序配合：

1. `JetBrains Mono`：正常文字；
2. `JetBrainsMono Nerd Font Mono`：Nerd Font 图标；
3. `JuliaMono`：前两者都没有的标准符号，包括 `⎇`（U+2387）。

JuliaMono 是等宽字体，这些符号的 advance 约 0.6em，和 JetBrains Mono 的单元格
一致，所以不会右边被裁。三套字体都不做子集、不写 `unicode-range`，完全由字体
自己的字符表决定覆盖；以后加符号只要字体里有就不需要改代码。

## 为什么不只用 Nerd Font

Nerd Font 补丁主要增加私有区图标，不补 `▤`、`⎇`、`❖`、`⚙` 这类标准 Unicode
符号，所以还需要 JuliaMono。

## 升级 / 重新生成

```sh
# JetBrains Mono：从上游 tag 取完整 TTF，转 woff2，保留全部字形。
# Nerd Font：从 Nerd Fonts release 取 JetBrainsMonoNerdFontMono-Regular.ttf。
# JuliaMono：从 https://github.com/cormullion/juliamono 取 JuliaMono-Regular.ttf。
node - <<'EOF'
const fs = require("fs");
const subsetFont = require("subset-font");
(async () => {
  for (const [src, dst] of [
    ["JetBrainsMono-Regular.ttf", "web/vendor/fonts/JetBrainsMono-Regular.woff2"],
    ["JetBrainsMonoNerdFontMono-Regular.ttf", "web/vendor/fonts/JetBrainsMonoNerdFontMono.woff2"],
    ["JuliaMono-Regular.ttf", "web/vendor/fonts/JuliaMono-Regular.woff2"],
  ]) {
    const buf = fs.readFileSync(src);
    const out = await subsetFont(buf, undefined, { targetFormat: "woff2", keepAllGlyphs: true });
    fs.writeFileSync(dst, out);
  }
})();
EOF
```

升级后跑 `zig test src/tests.zig`、`scripts/browser-test.sh`，并确认图标和标准符号
不再被右边裁掉。
