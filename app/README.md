# BA 寻宝助手 · 桌面版开发

[下载与使用](../README.md) · [构建与调试](vision-ml/README.md) · [识别与纠错](docs/desktop.md) · [兼容性](docs/pc-compatibility.md)

## 从源码运行

先按[构建说明](vision-ml/README.md)安装工具链、前端依赖和 Python 推理依赖。激活虚拟环境后，在 `app` 目录执行：

- `corepack pnpm@10.11.0 desktop:dev`：启动桌面调试窗口。
- `corepack pnpm@10.11.0 desktop:build`：生成新的 Windows x64 便携包，不覆盖已有目录。

## 桌面版如何工作

- [src/desktop](src/desktop) 是控制窗、概率叠加和手动刷新按钮共用的界面。四种语言的文案随程序打包。
- [src-tauri](src-tauri) 负责窗口捕获、棋盘与物品栏定位、校正记录和识别结果校验。[vision-ml](vision-ml) 默认用 CPU 识别棋盘，也可启用 DirectML 加速整盘读格。
- [wasm](wasm) 保留了源自上游的 Rust 代码。识别阶段通过 `wasm_solver::snapshot` 检查候选布局是否可行。目录沿用旧名，这部分直接编译到原生程序中。
- [exact-odds](exact-odds) 是桌面版的概率求解器，也是唯一随程序分发的 WebAssembly 模块。它统计符合当前读数和手动校正的布局，计算各格概率。

## 回归检查

在 `app` 目录完成构建后执行：

```powershell
corepack pnpm@10.11.0 test:desktop
node scripts/check-exact-odds.mjs
cargo test --release --locked --manifest-path wasm/Cargo.toml
cargo test --release --locked --manifest-path src-tauri/Cargo.toml --features custom-protocol --bin ba-treasure-overlay
```

部分图像测试需要 Windows OCR。活动切换、识别回放和历史测试的范围见[桌面验收记录](docs/desktop-acceptance.md)。

## 来源与许可

本项目基于 [terry-u16/schale-inventory-management](https://github.com/terry-u16/schale-inventory-management) 开发。感谢原作者的开源贡献。保留原作者的版权声明 `Copyright (c) 2024 terry_u16` 和 [MIT 许可证](LICENSE)。其他依赖与素材见[第三方说明](../THIRD_PARTY_NOTICES.md)。
