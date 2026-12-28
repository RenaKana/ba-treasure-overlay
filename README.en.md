# BA Treasure Assistant

[简体中文](README.md) | [繁體中文](README.zh-TW.md) | [日本語](README.ja.md) | English

See the odds of finding one of your selected items in each unopened cell, right on the Blue Archive treasure board. The Windows overlay reads the game window and calculates the odds on your PC. You choose which cells to open. The assistant never clicks in the game.

**Correct a misread and keep playing the same round.** Say you can see the hilt of a sword but don't know which way the blade points. Select the sword and click **Confirm type only**. The solver will keep every orientation that still fits.

[Download for Windows x64](https://github.com/RenaKana/ba-treasure-overlay/releases) · [Release notes](CHANGELOG.md) · [User guide](app/docs/desktop.md) · [Build from source](app/vision-ml/README.md) (docs in Chinese)

## Get started

Requires **64-bit Windows 10 or 11**. The portable build includes its own runtime. You don't need a separate Python installation or a dedicated GPU.

1. Close any previous version. Download the v0.2.0 Windows x64 ZIP and **extract the entire archive into a new folder**. Keep the `model` folder next to `ba-treasure-overlay.exe`.
2. Open the treasure board in the game and run `ba-treasure-overlay.exe`. Once you see **Model ready** or **DirectML ready**, select the game window and click **Connect**.
3. Switch back to the game and keep it in the foreground. After opening a cell, wait for **Updating** to disappear before choosing the next one.

**Auto** and **Highlight best** are on by default. Upgrades keep your saved preferences. In **Manual** mode, click **Scan again** or the refresh button to the left of the board after each move. Language and zoom controls are at the top of the control window.

**Switching events in the same window?** Stay connected. Wait for animations and speech bubbles to clear so the assistant can read the new board and item cards. In Manual mode, click **Scan again** once.

**Selected a cell but haven't opened it yet?** In Auto mode, selecting or deselecting cells updates the preview without changing the odds. The overlay hides the odds while the confirmation dialog is open. Cancel to see the previous odds again, or confirm to see updated odds for the new board.

## Choosing between CPU and GPU

The assistant uses the **CPU** by default. To have your GPU read the board, click **GPU acceleration** at the top of the control window. The CPU keeps working until you see **DirectML ready**. Hover over the button to check which GPU is in use.

- GPU acceleration uses the bundled DirectML runtime and requires a DirectX 12 compatible GPU and driver. You don't need CUDA. The GPU reads the full grid; the CPU still checks the counters and calculates the odds.
- Click **CPU** to switch back without reconnecting. The assistant remembers the last working setting. If the GPU becomes unavailable, it switches back to the CPU. Expand the message to see why.

## Read the overlay

| What you see | What it means |
| --- | --- |
| Cyan numbers and a solid outline | All unopened cells tied for the highest chance of finding a selected item. By default, a navy background and bold corners help these stand out on yellow cells. Click **Highlight best** to toggle this extra emphasis. |
| Dashed cyan outline and **Provisional odds** | The highest odds depend on an unconfirmed reading. If the purple outline moves, another cell may become the best choice. |
| Solid gold outline | The item has been located. The solver sets aside the cells inside the outline and subtracts one item from the remaining count. |
| Dashed purple outline | The solver assumes the item is here for now. The assistant checks its position again after your next move. |

Even the best cell can miss. The overlay clears the highlights while updating or when it cannot calculate the odds.

## Correct a misread

**No odds showing?** Make sure the board is visible, wait for any animation to finish, then click **Scan again**. You don't need to open another cell. If you see **Model stopped**, check the files as prompted and click **Restart model**.

**Wrong item or outline?** Click the affected cell on the **board in the control window**. Choose the correction that matches what you know.

| What you know | What to do |
| --- | --- |
| The item's full position | Select the item. Drag the outline or use the arrow keys, rotating it if needed. Include at least one revealed fragment and click **Confirm position**. |
| Only the item type | Select the item and click **Confirm type only**. The assistant will keep checking possible positions and orientations. |
| The current outline is wrong | Click **Reject this position** to rule out that placement for this round. |
| The state of one cell | Set it to **Unopened**, **Empty**, or **Completed**. |

The assistant scans again after an edit. Use **Undo last edit** to reverse a mistake, or click **Restore auto** on a cell to let the assistant read it again. **Reanalyze round** checks the rest of the board while keeping your corrections. **Reset round** clears the assistant's records for this round. The assistant also clears round-specific edits when it detects a new event or round, or when you disconnect.

- **Wrong or missing cell count:** Click the pencil below the preview, enter the number of **unopened cells**, and click **Apply corrections**. When you see **Tracks reveals**, the count follows your moves. For example, enter 37 and open one cell to see 36. Refreshing the same board won't reduce it. In Manual mode, click **Scan again** after each move.
- **Wrong round or completion status:** In the same dialog, edit the round or set an item to **Completed** or **Incomplete**. For an incomplete item, enter how many are left. To switch a field back to automatic recognition, click **Restore auto**, then **Apply corrections**.
- **Wrong dimensions or count:** Enter the dimensions and **remaining count** shown on the item card under **Item settings**, then click **Correct settings**.
- **Unopened cells misread:** Click **Select samples** and save one unopened cell of each appearance. Samples persist across rounds and restarts. You can update or clear them when the event changes.

## How the odds are calculated

- **Reading the board.** The assistant locates the board and item cards separately. Its local recognition models have about **3.5 million parameters** in total. They distinguish unopened cells, empty cells, and item fragments, then match each fragment to a card to estimate the item's position and orientation.
- **Checking the numbers.** If an item count is hard to read, the assistant uses the bundled PP-OCRv4 model. Windows OCR helps verify the number of unopened cells. If the counts conflict with the board, recommendations pause.
- **Counting layouts.** This project's exact solver, `exact_odds`, counts layouts consistent with the board, remaining items, and your corrections. For example, if a selected item covers a cell in 3 of 10 possible layouts, that cell shows 30%.

The release build doesn't keep a frame-by-frame archive of screenshots or recognition results. Samples you choose to save contain only the selected cell images and stay on your PC.

## Client compatibility

**You can usually resize a 16:9 window by dragging its edges.** The game does not need to match a preset resolution. Recognition tests using recorded frames include 1280×720, 1920×1080, 2560×1440 (QHD), and 3840×2160 (4K). After resizing, wait for the board to settle. In Manual mode, click **Scan again** once.

| Game environment | Tested in earlier versions |
| --- | --- |
| Chinese version · MuMu emulator | Window resizing and switching to and from fullscreen |
| Global version · Steam PC | 1280×720 (16:9) and 1280×960 (4:3) windows, plus 4K gameplay |
| Japanese version · PC client | Board recognition and the overlay in a live 4K game, plus screenshot replays of other board states |

Windows display scaling, fullscreen mode, and new event layouts can affect recognition. If it fails, try windowed mode. See the [compatibility notes](app/docs/pc-compatibility.md) (Chinese).

## Feedback

Please include the assistant version, game client, game language, what you did, and what you saw. A screenshot can help. Cover your account name, UID, and other personal information before sharing.

## Acknowledgments and license

This project grew out of [terry-u16/schale-inventory-management](https://github.com/terry-u16/schale-inventory-management). Thanks to the original author for sharing their work. The assistant uses Rust code derived from that project to check whether the detected items fit on the board. This project's `exact_odds` solver calculates the odds for each cell.

This is an unofficial tool and is not affiliated with the game publisher. The upstream [MIT license](LICENSE) and original author notices are retained. Rights to game screenshots, icons, and other assets remain with their respective owners. See the [third-party notices](THIRD_PARTY_NOTICES.md) for details.
