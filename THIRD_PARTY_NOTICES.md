# 第三方代码与素材

## 上游代码

本项目源自 [terry-u16/schale-inventory-management](https://github.com/terry-u16/schale-inventory-management)，桌面版改造基线为 `dea3ccbabff83060e2afd5f3a9d469c3ae983d04`。桌面版保留并修改了源自上游的 Rust 代码（[app/wasm](app/wasm)），识别时通过 `wasm_solver::snapshot` 检查局面是否有解。各格概率由本项目的 `exact_odds` 计算。

上游许可证为 MIT，版权声明为 `Copyright (c) 2024 terry_u16`。完整许可原文保留在根目录 [LICENSE](LICENSE) 与 [app/LICENSE](app/LICENSE)。请在源码及包含该代码的分发包中继续保留这些声明。

## 游戏画面、识别参考与图标

`app/src-tauri/tests/fixtures/` 含用户提供的 MuMu、Steam 国际服窗口截图、裁剪图和由它们生成的回归样本。截图中游戏图像、角色、UI 和商标的权利属于相应权利人；项目的 MIT 许可证不对这些第三方内容作重新授权。

生产识别代码还直接嵌入以下两张结构参考，不能将它们仅视为测试附件：

- `app/src-tauri/tests/fixtures/vision-hidden-tiles.png`
- `app/src-tauri/tests/fixtures/vision-selected-cover.png`

没有手动样本时，识别还会从当前游戏画面临时提取每轮开局的 45 格参考，仅保存在本机会话内存中，不写入磁盘或上传。玩家也可主动选取一个或多个未翻开方格；选中的 32×32 像素样本会保存在本机 `%APPDATA%\local.ba.treasure.overlay\cover-reference.json`，跨轮次和重启保留，不会上传。两种参考都不会新增仓库内的截图文件。自动参考和玩家样本均不会移除上述两张内置参考，也不改变现有截图和图标的权利归属。

来源和用途见 [vision-fixtures.md](app/src-tauri/tests/fixtures/vision-fixtures.md)、[PC 截图来源](app/src-tauri/tests/fixtures/pc-clients-provenance.md)、[4:3 截图来源](app/src-tauri/tests/fixtures/pc-global-four-three-provenance.md) 及同目录其他 provenance 文件。这些文件证明样本来源和测试用途，不等于权利人的再分发许可。

`app/src-tauri/icons/icon.ico` 未附独立来源或许可记录。当前 Tauri 构建默认将它编译进 Windows 资源，即使关闭安装包生成也会使用，不能直接删除。公开源码和二进制前，应核实截图、嵌入参考与图标的可再分发依据；需要替换时，应重新运行相应构建与识别回归。本项目不声称得到游戏开发商或发行商的认可。

## 本地识别模型和运行环境

桌面版随附本项目的读格、物品比对和背景复核三个 ONNX 图，以及判断物品碎片相对位置的 `pose.npz` 权重。这些权重在构建时随程序打包，无需下载训练样本。打包时还会从 RapidOCR 提取未修改的 PP-OCRv4 中文识别图 `ch_PP-OCRv4_rec_infer.onnx` 及其内嵌字符表，用于读取物品件数。该识别图来自 [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR) 和 [RapidOCR](https://github.com/RapidAI/RapidOCR)，Copyright (c) PaddlePaddle Authors / RapidAI contributors，适用 [Apache License 2.0](app/vision-ml/Apache-2.0.txt)，便携包中见 `licenses/Apache-2.0.txt`。

便携包的 `model/python/` 包含独立的 CPython 运行环境和 `LICENSE.txt`；NumPy、OpenCV、ONNX Runtime 的许可文件随这些组件保存在 `model/python/packages/` 下。安装推理依赖不会为游戏素材另行授予许可。

Windows x64 便携包使用 [ONNX Runtime DirectML 1.24.3](https://pypi.org/project/onnxruntime-directml/1.24.3/)，包含 CPU 和 DirectML 两种推理后端。其 MIT 许可证、第三方声明和隐私说明见 `model/python/packages/onnxruntime/`。随附的 [Microsoft DirectML 1.15.4](https://www.nuget.org/packages/Microsoft.AI.DirectML/1.15.4) 适用微软的单独许可，仅用于 Windows 推理；许可及第三方声明见[源码目录](app/vision-ml/DirectML)和便携包的 `licenses/DirectML/`。

## 外部依赖

前端依赖由 `app/package.json` 与 `app/pnpm-lock.yaml` 记录；桌面程序、原生布局校验库和概率求解器分别由 `app/src-tauri/Cargo.lock`、`app/wasm/Cargo.lock` 和 `app/exact-odds/Cargo.lock` 锁定。兼容性探针的依赖见 `compatibility_probe/requirements.txt`。

源码候选包不包含 `node_modules`、Rust registry、Python 环境或工具链。安装这些依赖时，各依赖原有许可证继续适用。React、Tauri、Windows bindings、windows-capture、image、serde、wasm-bindgen 等第三方代码不能仅凭本仓库的根许可证替代其自身的版权声明。

发布包含依赖代码的便携 EXE、WASM 或前端构建产物时，应按实际目标平台与依赖树收集完整许可证和 NOTICE 文本。仅列出包名或许可证简称不等于完成二进制分发义务。当前源码准备检查发现 Rust lockfile 内存在 MPL-2.0 依赖，部分其他平台 crate 的本地许可资料不可用，因此不宣称已完成全部平台的二进制许可证清单。
