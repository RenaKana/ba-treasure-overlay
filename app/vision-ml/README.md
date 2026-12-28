# 从源码构建 Windows 桌面版

直接使用 Windows 便携包请看[日用说明](日用说明.txt)。以下步骤面向从源码构建的开发者。

在 Windows x64 上安装 Visual Studio C++ Build Tools、WebView2、PowerShell 7.2+、Node.js 22、Corepack、Rust MSVC 工具链、wasm-pack 和 CPython 3.12 x64。首次构建需联网获取依赖。从仓库根目录运行：

```powershell
rustup target add wasm32-unknown-unknown
corepack pnpm@10.11.0 --dir app install --frozen-lockfile --ignore-scripts
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -m pip install -r app\vision-ml\requirements.txt
pwsh -File app\scripts\build-desktop.ps1 -Python .\.venv\Scripts\python.exe
```

默认输出到新目录 `release/BA-Treasure-Overlay-v0.2.0-windows-x64`。再次构建请用 `-Destination` 指定另一个新目录。脚本不会覆盖现有安装。分发前请按[第三方说明](../../THIRD_PARTY_NOTICES.md)核对分发许可并附上目标平台的依赖许可证。

### CPU 与 DirectML 的依赖

`requirements.txt` 为本机回放和提取 OCR 模型准备依赖。RapidOCR 会安装 CPU 版 `onnxruntime`，它和 `onnxruntime-directml` 使用同一个 Python 包名。请勿在同一环境里混装两个版本。

桌面构建脚本用所选 Python 的 pip 将 `onnxruntime-directml==1.24.3` 单独安装到 Cargo 目标目录，按版本和 Python ABI 复用。便携包只收录这一套运行库，包含 CPU 和 DirectML 两种执行后端。构建时验证两个后端均已打包，并在 CPU 上跑一次实际预测；无独立显卡也能构建。

### 开发调试

同一条命令加 `-Dev` 即可启动 Tauri 开发窗口。它会在 Cargo 的 `debug/model` 准备独立运行环境，再次运行会更新识别代码和权重。切换 Python 或推理依赖版本后，使用新的 `CARGO_TARGET_DIR` 重新准备运行环境。开发模式不写便携包目录。

在 `app` 目录并已激活上述虚拟环境时，也可以用 `corepack pnpm@10.11.0 desktop:build` 或 `corepack pnpm@10.11.0 desktop:dev`。旧命令 `scripts/build-daily.ps1` 转到同一构建脚本。单独编译 Rust 的 exe 不包含同级 `model` 目录。

## 运行链路

- `app/src-tauri` 在本机捕获窗口，读取棋盘、卡片和 HUD，通过标准输入输出调用本地识别进程。CPU 进程负责默认识别、件数复核和故障回退。
- 启用 GPU 加速后，独立进程用 DirectML 预热读格模型，处理 45 格和 3 张卡片组成的固定批次。预热时继续用 CPU，设备不可用时自动切回 CPU。小批量复核、物品比对和概率计算仍在 CPU 上运行。
- `weights/` 中的三个 ONNX 图负责读格、比对物品和复核背景，`pose.npz` 用于判断碎片在整件物品中的相对位置。合计 3,499,477 个参数，包括原结构的 2,051,066 个、遮挡复核增加的 981,979 个和位置分类的 466,432 个。各阶段明细见 [model.json](weights/model.json)。
- 物品件数模糊时，另用从 RapidOCR 1.4.4 提取的 PP-OCRv4 识别图。它不计入上述参数总数，也不依赖云服务。
- `app/wasm` 作为原生 Rust 库参与识别，检查物品布局是否可行。开发版和发布版的概率计算均使用 `app/exact-odds`，构建时只生成这一份 WebAssembly 模块。
- 构建结束时用仓库已有的戒指棋盘检查打包后的识别进程。可以用 `python -B app/vision-ml/check_package.py <exe路径>` 单独复测。

## 回归检查

在 `app` 目录执行 `corepack pnpm@10.11.0 test:desktop`；构建完成后可运行 `cargo test --locked --release --manifest-path src-tauri/Cargo.toml --features custom-protocol --bin ba-treasure-overlay`。部分图像测试需要 Windows OCR。只检查活动切换和同轮校正，在命令末尾加 `-- recovery::tests vision::activity::tests`。这些测试覆盖短暂遮挡、连续确认新卡面、撤销校正等情形。更多用例见[桌面版验收记录](../docs/desktop-acceptance.md)。

`capture-fixtures` 是仅供维护者复测额外实拍样本的可选特性。它从 `src-tauri/tests/fixtures/` 读取 12 月的日服、国际服棋盘，从其中的 `hybrid-ocr/` 读取多位置计数样本。这些额外画面不随源码或便携包分发。

### 旧版只作离线对照

将 [v0.1.0 便携包](https://github.com/RenaKana/ba-treasure-overlay/releases/tag/v0.1.0) 解压到另一个文件夹，不覆盖日用包。在 `app` 目录用同一张图对照：

```powershell
$frame = (Resolve-Path .\src-tauri\tests\fixtures\vision-full-watergun.png).Path
& '旧版目录\ba-treasure-overlay.exe' --inspect-image $frame
& '新版目录\ba-treasure-overlay.exe' --inspect-image $frame
```

`--inspect-image` 只检查原生识别，不能用来比较小模型的最终推荐或刷新耗时。新版还支持 `--inspect-sequence`，可按顺序传入同一轮的多张截图。验证随包模型请用上面的 `check_package.py`。
