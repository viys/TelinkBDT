# TelinkBDT

终端里的 Telink 烧录器。默认是全屏界面，也可以按官方 BDT 的写法直接下命令。协议对齐 Burning and Debugging Tool 5.9.6 里 `TGui/cmd_tool/TC.exe` 的 libusb 通道：VID `248A`，bulk 端点 `0x05` / `0x84`，16 字节帧头，以及 DUT mailbox 上的 `0x40` / `0x4d` / `0x41` / `0x50`。

DUT 固件留在你本机的 BDT 目录里，运行时去读，不会打进这个仓库。

## 安装

预编译包覆盖 Windows、macOS 和 Linux，安装时不需要 Rust。仓库是私有的，先登录 GitHub CLI，再下载发布包。

Windows PowerShell：

```powershell
$dir = Join-Path $env:TEMP "telinkbdt"
New-Item -ItemType Directory -Force -Path $dir, "$env:USERPROFILE\.cargo\bin" | Out-Null
gh release download --repo viys/TelinkBDT --pattern "telinkbdt-x86_64-pc-windows-msvc.zip" --dir $dir --clobber
Expand-Archive -Path (Join-Path $dir "telinkbdt-x86_64-pc-windows-msvc.zip") -DestinationPath $dir -Force
Copy-Item (Join-Path $dir "telinkbdt.exe") "$env:USERPROFILE\.cargo\bin\telinkbdt.exe" -Force
```

macOS 或 Linux。把压缩包名字换成当前机器的目标：`telinkbdt-aarch64-apple-darwin.tar.xz`、`telinkbdt-x86_64-apple-darwin.tar.xz`、`telinkbdt-aarch64-unknown-linux-gnu.tar.xz`、`telinkbdt-x86_64-unknown-linux-gnu.tar.xz`。

```bash
dir=$(mktemp -d)
gh release download --repo viys/TelinkBDT --pattern 'telinkbdt-x86_64-unknown-linux-gnu.tar.xz' --dir "$dir" --clobber
tar -xJf "$dir/telinkbdt-x86_64-unknown-linux-gnu.tar.xz" -C "$dir"
mkdir -p "$HOME/.cargo/bin"
cp "$dir/telinkbdt-x86_64-unknown-linux-gnu/telinkbdt" "$HOME/.cargo/bin/telinkbdt"
```

从源码安装：

```bash
cargo install --git https://github.com/viys/TelinkBDT
```

二进制放到 Cargo 的 bin 目录，也就是 Windows 上的 `%USERPROFILE%\.cargo\bin`。

## 烧录器

蓝色灯，驱动是 WinUSB（Zadig 里选 WinUSB）。这是 libusb 通道。

绿色灯走 Windows 打印机驱动，这个程序打不开。那种模式请继续用 BDT 自己的 `Cmd_download_tool.exe`。

## 用法

```text
telinkbdt
telinkbdt --plain
telinkbdt devices
telinkbdt setchip TL721X
telinkbdt TL721X wf 0 -i app.bin
telinkbdt flash app.bin --chip B85
telinkbdt rf 0 -s 16
telinkbdt --dry-run TL721X wf 0 -i app.bin
```

没有参数时进入全屏界面：

| 键 | 作用 |
| --- | --- |
| `f` | 烧录，接着输入固件路径 |
| `e` | 擦除，例如 `0 64k` |
| `d` | 列出 EVK |
| `a` | 激活并读芯片 id |
| `s` | 链路测试 |
| `c` | 切换芯片 |
| `i` | 读芯片 id |
| `Esc` | 藏起界面，落到 `telinkbdt>`。同一套命令在这里照样能跑，`shell` 打开 PowerShell |
| `Esc` | 从命令行回到界面 |
| `q` | 退出 |
| `Ctrl+C` | 退出 |

界面藏起来之后，原来的终端还在。这不是把进程切走，烧录命令仍然由这个程序执行。

`--plain` 是逐行模式，适合脚本外面的手工输入。脚本直接带命令即可，不需要界面。

芯片型号用官方名字：`TL721X`、`B85`、`8258`、`B91`、`9518` 这些都能认。不会默认猜一个型号。`setchip` 写到 `%APPDATA%\telinkbdt\config.json`。

BDT 目录按这个顺序找：`--bdt-home`、配置文件、环境变量 `TELINKBDT_HOME`、`%USERPROFILE%\Desktop\BDT\release_v5.9.6`。

## 命令

和 `TC.exe` 对齐的写法：

```text
wf 0 -i app.bin          擦除覆盖到的 4KB 扇区并写入
wf 0 01 02 03 04         写四个字节
rf 0 -s 16               读 16 字节
rf 0 -s 4k -o out.bin    读到文件
ef 0 -s 64k              擦除
wc 0x80140822 e7         写内核地址
rc 0x80140100 -s 4       读内核地址
ac                       激活
sws b0 10 b0 10          链路测试
rst -f                   复位 flash 控制器（仅确认过寄存器的型号）
rst -c                   按配置从 SRAM 启动
fi                       读产品 id
pc                       读 PC
devices                  列出 EVK
```

长度可以写 `16`、`0x100`、`1k`、`512K`、`1m`。

`rf` 是 SWS 内存读。它不是已经从 `TC.exe` 里确认过的 flash 窗口读取，地址必须是内核当时能直接读到的映射。

多个 EVK 时用 `--index N`。`--verbose` 打印 USB 帧。`--force` 在芯片 id 对不上、或地址没有 4KB 对齐时继续。`--mailbox ADDR` 覆盖 DUT mailbox 基址，默认用该型号在 `config.ini` 里的加载地址。

`--dry-run` 不打开 USB，只把将要发送的 mailbox 命令在内存里走一遍。

## 还没有做的命令

`ulf`、`lf`、`wa`、`ra`、`fwf`、`sboot`、`wnvm` 这些操作码没有从 `TC.exe` 里确认到。程序会直接报错，不会猜一个包发出去，也不会转去调用 `TC.exe`。这些操作仍用 BDT 目录里的 `TGui\cmd_tool\TC.exe`。

`sws` 会读产品 id 并对照芯片表。官方的 SWS 速度口令会打印出来，但速度寄存器的写包没有确认，所以不会发送。

深度睡眠唤醒用的重新上电时序也没有还原。`ac` 只会在知道寄存器的型号上写暂停字节，然后读 id。

## 构建

```text
cargo test
cargo build --release
```

目标目录里的 `telinkbdt.exe` 就是命令。第一次在这台机器上跑之前，用 Zadig 把蓝色灯的 EVK 装成 WinUSB。
