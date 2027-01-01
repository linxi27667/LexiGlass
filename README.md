# 🫧 琉璃记 · LexiGlass (v0.3.0)

> **Modern Frosted-Glass Vocabulary & Everything Memory Studio with FSRS-5 Scheduler, 365-Day Learning Analytics & Floating Corner Quick-Jot Bubble**  
> 基于 **Rust (Tauri v2 + window-vibrancy)** 架构设计的现代毛玻璃全能记忆与大屏角落「随手记」气泡软件。设计风格融合 **网易云音乐桌面端（极光流光毛玻璃 + 桌面歌词胶囊）** 与 **OpenAI Codex / Raycast（极夜暗黑玻璃面板 + 全键盘流交互）**。

---

## ✨ v0.3.0 核心升级特性

1. **🧠 双引擎间隔重复调度：FSRS-5 + 经典 SM-2 自由切换 (`fsrs.rs`)**
   - 原生 Rust 实现 **FSRS v4.5/v5（19 权重幂律遗忘曲线）**，实时追踪每张卡片的记忆稳定性 `stability (S)`、难度 `difficulty (D)`、已过去天数 `elapsed_days`、规划间隔 `scheduled_days` 与提取概率 `retrievability (R)`；
   - 工具栏与设置面板支持在 **FSRS-5** 与经典 **SM-2** 间一键切换，四档评分按钮实时预览下次复习间隔；
   - **100% 向后兼容 v0.2.0 持久化状态 JSON**：老卡片切入 FSRS-5 时自动按原有间隔与 EF 平滑自举。

2. **📊 365 天学习热力图、30/90 天负荷预测与保留率校准审计 (`analytics.rs` / `forecast.rs` / `calibration.rs`)**
   - 持久化每日复习流水 (`review_logs`)，自动计算 **365 天 GitHub 风格学习热力图**、当前连续打卡天数 / 历史最长 Streak、总计与近 30 天记忆保持率；
   - **`forecast.rs`（30/90 天复习负荷确定性/蒙特卡洛预测引擎）**：基于当前卡片 `S`/`D`、目标保留率 `R` 与每日新卡预算，精准预测未来 30/90 天每日到期复习量（含蒙特卡洛 `p50`/`p90` 分布）、峰值拥堵预警与二分求解建议每日新卡上限；
   - **`calibration.rs`（保留率校准与词库健康审计器）**：按预测保留率分桶计算实际回忆率 **Brier Score / RMSE / ECE** 偏差（兼容历史日志自动重放 FSRS 轨迹），识别「水蛭卡（Leech）」与畸高难度词条，并支持零外部依赖标准化 JSON / TSV 导出。

3. **📦 词库双向导入 / 导出中心 (`io_deck.rs`)**
   - 支持 **JSON 完整备份**、**RFC 4180 标准 CSV**（完整转义逗号、双引号与单元格内换行）以及 **Anki TSV**（自动兼容 `#separator:tab` / `<br>` 换行与标签）；
   - 导入时按 `(deck_id, front)` 自动去重，并支持选择「跳过重复」或「覆盖更新内容同时保留复习进度」，Tauri 桌面模式与浏览器独立模式双端可用。

4. **🎓 记单词 + ⚡ 记万物 + 🫧 大屏角落随手记气泡**
   - **内置完整四六级真题词库（1,534 张卡片开箱即用）**：CET-6 50 组 1,000 词 + CET-4 27 组 528 词 + 嵌入式 Linux / C / Rust 记忆卡；
   - **灵活的本地 Obsidian 词库同步（无任何硬编码个人路径）**：支持界面设置与环境变量 `LEXIGLASS_VAULT_DIR`，同时解析《六级单词.md》与《四级单词.md》；
   - **3D 琉璃闪卡 / 沉浸听写 / 词表遮挡自测 / `Ctrl+K` 全局检索 / 角落悬浮随手记气泡** 全键盘流操作。

---

## 🚀 快速启动与构建方式

### 方式一：零等待即刻启动（Windows 桌面应用窗口模式）
无需等待 Rust 编译，直接双击项目根目录下的启动脚本即可使用完整功能（含 FSRS-5、365 天热力图与导入导出）：
- 双击 **`启动-琉璃记主界面.bat`**：以无地址栏独立桌面窗口启动「琉璃记 · LexiGlass」主工作台。
- 双击 **`启动-大屏角落随手记气泡窗.bat`**：直接在大屏幕右下角弹出 **360×440 独立毛玻璃「随手记」气泡窗口**。

### 方式二：编译与测试原生 Rust (Tauri v2) 应用
```powershell
# 运行 Rust 单元测试（FSRS-5 算法、SM-2 兼容、365天热力图/Streak、CSV/Anki TSV/JSON 往返、Obsidian 同步）
cd src-tauri
cargo test

# 编译 Release 版原生程序
cargo build --release
```
或使用根目录构建脚本：
```powershell
pwsh -ExecutionPolicy Bypass -File .\build-rust.ps1
```
如需在桌面端自动绑定本地 Obsidian 词库目录，可通过界面 **`⚙️ 词库设置`** 配置，或在启动前设置环境变量：
```powershell
$env:LEXIGLASS_VAULT_DIR = "D:\Notes\Vocabulary"
```

> **Linux 编译提示**：在 Ubuntu / Debian 上构建或运行 `cargo test` 需先安装 Tauri v2 系统依赖（`libwebkit2gtk-4.1-dev`、`libayatana-appindicator3-dev`、`librsvg2-dev`、`libxdo-dev`、`libssl-dev` 等，详见 `.github/workflows/ci.yml`）。

---

## 📂 目录结构

```text
LexiGlass/
├── .github/workflows/ci.yml          # GitHub Actions CI (Windows + Ubuntu cargo test & 安全检查)
├── LICENSE                           # MIT License
├── PROMPT.md                         # 深度优化版全栈产品与架构提示词 (Master Prompt)
├── README.md                         # 项目说明文档
├── 启动-琉璃记主界面.bat             # 一键启动主工作台独立窗口
├── 启动-大屏角落随手记气泡窗.bat     # 一键在大屏右下角弹出「随手记」毛玻璃气泡窗
├── build-rust.ps1                    # Rust (Tauri v2) 环境检查与一键编译脚本
├── src-tauri/                        # Rust 后端核心源码
│   ├── Cargo.toml                    # Rust 依赖配置 (v0.3.0, tauri v2, window-vibrancy, serde...)
│   ├── tauri.conf.json               # 双窗口配置 (main 主窗口 + bubble 角落置顶透明窗)
│   ├── icons/                        # 应用图标资源 (icon.ico / PNG)
│   └── src/
│       ├── main.rs                   # Windows 子系统入口
│       ├── lib.rs                    # Tauri IPC 命令（调度切换 / 热力图分析 / 导入导出 / Obsidian）
│       ├── models.rs                 # 卡片 / FSRS-5 状态 / 复习流水 / SM-2 向后兼容数据结构
│       ├── fsrs.rs                   # FSRS v4.5/v5 19权重间隔重复引擎与单元测试
│       ├── forecast.rs               # 30/90天复习负荷确定性/蒙特卡洛预测、拥堵预警与新卡上限推荐
│       ├── calibration.rs            # 保留率分桶 Brier/RMSE 校准、水蛭卡健康审计与 JSON/TSV 导出
│       ├── analytics.rs              # 365天热力图、Streak、保持率与7日负荷预测引擎
│       ├── io_deck.rs                # JSON 备份 / RFC 4180 CSV / Anki TSV 双向导入导出引擎
│       ├── storage.rs                # 本地状态持久化、SM-2/FSRS 统一调度与兼容性单测
│       └── obsidian_sync.rs          # Obsidian 目录解析、Markdown 双向同步与单元测试
└── ui/                               # 现代毛玻璃前端视图层
    ├── index.html                    # 主工作台视图 (含 FSRS/SM-2 切换、热力图面板、导入导出中心)
    ├── bubble.html                   # 独立大屏角落「随手记」悬浮气泡窗视图
    ├── styles.css                    # 网易云流光 × Codex 深空毛玻璃样式表
    ├── app.js                        # 双模运行引擎 (Tauri IPC + 完整浏览器 FSRS-5/分析/IO 回退)
    └── data/
        └── builtin_decks.js          # 内置 1,534 张四六级核心词与技术记忆卡数据
```

---

## 📄 开源协议

本项目基于 [MIT License](LICENSE) 开源。
