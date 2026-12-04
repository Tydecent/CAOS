# 构建

构建机要求 x86_64 Linux（实测环境为 24 核、约 14 GiB 内存）。`./manage.sh` 是唯一项目管理入口。

## 依赖

基本依赖（Debian/Ubuntu 包名）：

```bash
sudo apt-get install build-essential git wget curl cpio unzip rsync bc file \
    python3 perl bison flex libncurses-dev libssl-dev musl-tools squashfs-tools
```

Rust 侧（MSRV 1.88）：

```bash
rustup toolchain install stable
rustup target add x86_64-unknown-linux-musl
```

`musl-gcc`（`musl-tools` 包）是必需的：`ring` 的 C/汇编代码必须用 musl C 工具链编译。`./manage.sh doctor` 会检查 `rustup target`、`musl-gcc`、`unsquashfs`、`python3`、`file` 等前置条件，缺失时直接失败。

Buildroot 会自行构建 host 工具（host-genimage、host-mtools、host-dosfstools、host-grub2 等），不需要手工安装。UEFI 启动链使用 Buildroot 2026.08.1 自带的 GRUB 2.14 x86_64-efi 包（只选择 `BR2_TARGET_GRUB2_X86_64_EFI`，不含任何 BIOS 平台）。

## 网络要求

构建需要网络，至少能访问：

- `https://crates.io` 及其索引（Rust 依赖）；
- Buildroot 源码镜像（优先 `https://sources.buildroot.net`，失败时按 Buildroot 默认逻辑回退上游）；
- 内核、工具链、BusyBox、util-linux、cryptsetup 等包源码。

下载缓存指向 `output/dl/`。首次完整构建需下载数百 MiB；网络不可用会在下载阶段失败，请修复网络后重试。

## 一键构建

```bash
./manage.sh doctor              # 环境体检：工具链、Rust target、Buildroot 树
./manage.sh build -j 8          # 构建（Stage 1-3/5）
./manage.sh verify              # 验收（Stage 4，只读，可单独反复执行）
./manage.sh package             # 打包 dist/（镜像产物 + SHA256SUMS + build-info）
```

全部配置走 CLI 参数（`--help` 查看完整清单）：

| 参数 | 作用 |
| --- | --- |
| `-o` / `--output` | 输出目录 |
| `-b` / `--buildroot` | Buildroot 源码树 |
| `-d` / `--download-dir` | 下载缓存 |
| `-j` / `--jobs` | 并行度 |
| `--skip-clippy` | 跳过 lint |
| `--clean` | 构建前清空输出目录（仅本地排查用） |

不读取 `JOBS` 等环境变量；构建机内存较小时用 `-j 8` 限制并发。`manage.sh` 使用 `set -Eeuo pipefail`，任一阶段失败立即退出；构建期间持有 `output/.state/build.lock` 排他锁，重复启动会直接报错。

## 构建阶段

1. 前置检查：确认 `x86_64-unknown-linux-musl` target 已安装（缺失时只报告，不自动安装）；
2. `cargo build --release --locked --target x86_64-unknown-linux-musl`，检查 `file` 输出包含 `statically linked`（或 `static-pie linked`），运行 `cargo clippy --release --locked -- -D warnings`，将二进制安装到 overlay；
3. 执行 `make O=<output> BR2_EXTERNAL=caos-buildroot caos_defconfig`；
4. 执行完整 Buildroot 构建（耗时最长）；成功后写入 `output/.state/{config.env,build-info.json}`；
5. `verify` 验证分区表、ESP、GRUB 命令行、内核配置与镜像内容（方法见 [verification.md](verification.md)）；`package` 生成产物清单与 `SHA256SUMS`。

首次构建（含下载、工具链、内核、squashfs、镜像）在 24 核机器上通常需要 15–40 分钟，取决于网络、内存与 CPU；增量构建快得多。

## 产物

```
output/images/bzImage                        # 内核
output/images/efi-part/EFI/BOOT/bootx64.efi  # Buildroot GRUB EFI 应用
output/images/boot.vfat                      # p1 的 FAT32 ESP
output/images/public.vfat                    # p4 的空 FAT32 CAOSPUBLIC 卷
output/images/rootfs.squashfs                # p2 的只读根文件系统
output/images/sdcard.img                     # 完整可烧录 GPT 镜像
```

`boot.vfat` 由 `mkfs.vfat` + `mcopy` 生成，包含 `\EFI\BOOT\BOOTX64.EFI`、`\EFI\BOOT\grub.cfg` 和 `\zImage`；`public.vfat` 由 `mkfs.vfat -F 32 -n CAOSPUBLIC` 生成，构建时为空。`sdcard.img` 由 `genimage` 以 `partition-table-type = "gpt"` 生成，按 CAOSBOOT/CAOSROOT/CAOSDATA/CAOSPUBLIC 顺序写入四个分区；整个过程不需要 loop mount、mount 或 root 权限。

镜像内 `/usr/bin/caos-ca` 由 Buildroot fakeroot 阶段记录为 `root:root 0755`；构建主机上的 overlay 源文件保留构建用户的属主，这是无 root 构建的正常行为，最终 squashfs 中为 root。

## 内核版本选择

Buildroot 2026.08.1 菜单中的"最新版本"是 7.1，但不是 LTS。本配置选用同一 tag 内提供哈希与 header 系列的 **Linux 6.18 LTS（6.18.55）**：

- 版本由 `BR2_LINUX_KERNEL_CUSTOM_VERSION_VALUE="6.18.55"` 固定；
- 配置以 `x86_64_defconfig` 为基础，合并 `caos-buildroot/board/caos/linux.fragment`；
- 最终配置可在 `output/build/linux-6.18.55/.config` 复核（见 [verification.md](verification.md)）。

EDK2 是固件/QEMU 镜像包，不在启动链内；镜像假定目标机已有 x86_64 UEFI 固件，直接加载 ESP 上的 `BOOTX64.EFI`。

## CI 编译缓存

`.github/workflows/image.yml` 配了两层 GitHub Actions 缓存，避免每次 push 都重跑全量构建：

| 缓存 | 路径 | 键 | 作用 |
| --- | --- | --- | --- |
| rust-cache | `caos-ca/target` | 由 `Swatinem/rust-cache` 按 `Cargo.lock` 管理 | 复用 cargo 依赖与增量编译产物 |
| state | `output/`（整棵） | `br2-state-<schema>-<Buildroot 版本>-<构建输入指纹>-<工作目录指纹>-<run_id>` | 复用包 stamp、交叉工具链、已安装产物、源码包、内核与 GRUB 产物 |

`state` 命中后，Buildroot 会认为所有包都已构建，`make` 只重跑 `target-finalize`、`rootfs.squashfs` 打包与 `genimage`，整条流水线（含 Rust 构建、验收、缓存读写、产物上传）约 5–10 分钟。只改 Rust 代码或 `rootfs-overlay/` 时都能命中：overlay 在每次 `target-finalize` 时重新落盘，`post-*.sh` 也每次重新执行。

缓存整棵 `output/` 而不是逐个挑子目录，是因为 Buildroot 的内部布局（staging、`include/config`、per-package 目录）随版本变化，漏一个就等于白缓存；`output/` 本来就是一次构建的全部状态，整体搬运最不容易出错。

构建输入指纹只覆盖"会改变 Buildroot 产物"的文件：`caos-buildroot/configs/*`、`external.{desc,mk}`、`Config.in`、`board/caos` 下的内核/BusyBox 片段、musl 补丁、`grub*.cfg`、`genimage.cfg`、`users.txt`，以及 `manage.sh` 与 `script/`。以下内容**刻意排除**，因为它们每次构建都会重新应用：`board/caos/rootfs-overlay/**`、`post-build.sh`、`post-fakeroot.sh`、`post-image.sh`、`validate-image.py`。

改动指纹覆盖的文件（例如调整 `linux.fragment` 或 musl 补丁）会换 key，从而回到全新构建。这是刻意的取舍：Buildroot 不会因为片段或补丁内容变化而自动 `dirclean` 相关包，复用旧状态会产出与配置不符的镜像。

缓存是尽力而为的加速手段，不影响正确性：

- 恢复后先用一次静态编译探针验证交叉工具链；探针失败、或恢复过程本身报错，就丢弃整份 `output/` 重新构建；
- 缓存键里带工作目录指纹（Buildroot 的 host 工具链里存着绝对路径），换目录或换仓库名不会错误复用；
- `state` 只在 push / tag / 手动触发时落盘；PR 只读不写，避免每个 PR 各占几 GB 把仓库缓存配额挤爆。构建失败也会保存——Buildroot 的 stamp 只在包成功后才写入，半成品状态可以直接续跑；
- 键带 `run_id`，每次运行都写一份新状态，`restore-keys` 前缀匹配总是取最新的一份；旧条目由 GitHub 的 LRU 在超配额时自动淘汰。

手动触发时可勾选 `disable_cache` 忽略全部缓存（排查"是不是缓存的锅"时用）；改 `CACHE_SCHEMA` 环境变量可一次性失效所有旧缓存。本地构建（`./manage.sh build`）本来就复用 `output/`，不需要额外开关。
