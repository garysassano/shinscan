<p align="center">
  <img src="shinscan/app/assets/shinscan-icon.png" alt="" width="112" height="112">
</p>

<h1 align="center">ShinScan</h1>

<p align="center">
  Scan paper, receipts, cards and photos on Windows, and get clean, straight files out.
</p>

<p align="center">
  <a href="https://github.com/garysassano/shinscan/releases/latest"><b>Download for Windows</b></a>
</p>

![A letter in ShinScan after clean-up: white paper, dark text, straightened](docs/images/cleaned-letter.png)

## What it does

- **Works with the scanner you have.** ShinScan finds USB and network scanners by itself, flatbed or with a document feeder. It speaks eSCL (AirScan), WIA and TWAIN, including older 32-bit drivers.
- **Tidies up each page.** It straightens, crops, turns text upright, whitens the paper, darkens the ink and removes dust and hairs.
- **Knows what you scanned.** Letters, receipts, cards and photos each get settings that suit them. A bank card or ID is cut out along its rounded corners, at its exact size.
- **Puts front and back on one sheet.** Scan a card, turn it over, scan again. Both sides go on one A4 page at real size.
- **Never touches the original.** Every change can be adjusted or reset later. ShinScan can also keep the untouched scans in a folder of their own.
- **Opens earlier scans again.** Every raw scan is kept, and so are the pages you made from it. Open either one next month, change something and export it again, without scanning it twice. Images and PDFs from other people or computers are kept the same way.
- **Exports what you need.** PDF, TIFF, PNG or JPEG, at the resolution you choose. One page, all of them in one PDF, or a separate PDF for each. Three ready-made qualities, or set every detail yourself.
- **Stays on your computer.** No account, no cloud, no upload.

| Before and after | Choose how to scan |
|---|---|
| ![The same receipt before and after: gray paper on the left, clean and white on the right](docs/images/before-after.png) | ![The scan settings: scanner, source, detail and bit depth](docs/images/scan-settings.png) |

## Install

You need Windows 10 or 11 (64-bit) and a scanner whose driver is installed. Many network scanners work without a driver.

1. Download the `.zip` from the [latest release](https://github.com/garysassano/shinscan/releases/latest).
2. Unpack it to any folder. Keep the files in it together.
3. Start `ShinScan.exe`.

Windows may warn that it doesn't know the app, because ShinScan isn't signed yet. Choose **More info**, then **Run anyway**.

To remove ShinScan, delete the folder. Your settings are in `%APPDATA%\ShinScan`, and you can delete that too.

## Use

1. **Scan.** Place the page and press **Scan**. The button beside it shows your scanner. Click it to choose the feeder or the resolution. Your choices are remembered. The **+** beside **Pages** opens an earlier scan, a page you made from it, or any image or PDF. You can also drop files on the window.
2. **Adjust.** Pages are listed on the left, their settings are on the right. A dot marks a section you changed. **Reset** takes the changes back, **Use on all pages** copies them to every page.
3. **Fix by hand if needed.** **Crop and straighten** has a crop by hand, **Clean up** heals marks and blacks out private text. **Before** and **After** below the page show what the changes do, and **Split** shows both with a line you can drag. Drag to move around the page; with a tool open, hold `Space`.
4. **Export.** The button at the top right exports every page, the one below a page only that page. Choose the file type and the quality. The file goes to your scans folder, or anywhere else with **Change…**.

| Shortcut | |
|---|---|
| `Ctrl+Enter` | Scan |
| `Ctrl+O` | Open an earlier scan or a file |
| `Ctrl+E` | Export |
| `Ctrl+Shift+E` | Export this page |
| `Ctrl+R` | Turn the page right |
| `Ctrl+D` | Duplicate the page |
| `Delete` | Remove the page |
| `\` | Switch between before and after |
| `Ctrl+0` | Fit the page in the window |

**Settings**, at the bottom left, has the light and dark theme, the text size, the export folder and three styles for the panel on the right. **About** shows which version you have.

## Build it yourself

You need [Rust](https://rustup.rs) with the MSVC toolchain, the Visual Studio C++ build tools, the Windows 11 SDK and PowerShell 7.

```powershell
git clone --recurse-submodules https://github.com/garysassano/shinscan.git
cd shinscan
rustup target add i686-pc-windows-msvc
pwsh -File shinscan/tools/package.ps1
```

The app is then in `shinscan/target/package`. The window is drawn with [Rune](https://github.com/anomalyco/rune), which the clone brings along.

How ShinScan works inside: [spec](docs/SPEC.md) and [list of controls](docs/CONTROLS.md).
