# CAOS — 气隙证书颁发机构操作系统

CAOS 是一套可烧录到 x86_64 机器（SD 卡 / U 盘 / 磁盘）的气隙证书授权系统：内核与 rootfs 完全不含网络栈，证书的签发、吊销、校验都在物理 console 上离线完成。

- **`caos-ca`**：Rust 编写的命令行 CA 工具，覆盖根/中间 CA 初始化、终端证书签发、CSR 签名、列表、吊销、证书与私钥导出、完整性校验。产物是静态链接的 `x86_64-unknown-linux-musl` ELF。
- **Buildroot 镜像**：标准 GPT —— 64 MiB FAT32 ESP + 只读 squashfs 根 + 预留 LUKS2 数据分区 + 64 MiB FAT32 交换分区；纯 x86_64 UEFI（GRUB EFI）启动，无 Legacy BIOS/CSM。内核 `CONFIG_NET=n`，rootfs 不含网络客户端或远程登录服务。

> **验证状态**：QEMU/OVMF 全流程验证（UEFI→GRUB→内核→init→login、LUKS2 格式化/打开），并在多数真实硬件上启动成功；已知华硕部分机型无法启动（见 [docs/troubleshooting.md](docs/troubleshooting.md#asus-兼容性)）。GRUB 与内核**未做 UEFI Secure Boot 签名**，部署时需关闭 Secure Boot 或自行签名。

## 快速开始

### 1. 构建

构建机：x86_64 Linux。依赖安装与网络要求见 [docs/build.md](docs/build.md)。

```bash
./manage.sh doctor              # 环境体检：工具链、Rust target、Buildroot 树
./manage.sh build -j 8          # 构建
./manage.sh verify              # 验收（只读，可反复执行）
./manage.sh package             # 打包 dist/
```

### 2. 烧录

> **警告：写错设备会覆盖整盘数据。** 先用 `lsblk` 核对设备名、容量和型号，并备份证书数据。

```bash
lsblk -o NAME,SIZE,MODEL,TRAN
sudo ./manage.sh flash /dev/sdX          # 交互模式；--keep 保留数据分区 / --erase 整盘重写
```

非交互、`--dry-run` 与启动要求（UEFI-only、Secure Boot）见 [docs/operations.md](docs/operations.md#烧录)。

### 3. 首次启动

1. GRUB 菜单选 console：`CAOS - Local Console`（本地屏幕）或 `CAOS - Serial Console (115200)`（串口）；LUKS 口令提示出现在所选 console 上。
2. 格式化数据分区（p3，**会擦除全部内容**）：

```bash
blkid -t PARTLABEL=CAOSDATA -o device   # 确认设备名
cryptsetup luksFormat --type luks2 --label CAOSDATA /dev/sdX3
cryptsetup luksOpen /dev/sdX3 caos-data
dmsetup mknodes
mkfs.ext4 -L CAOS-DATA /dev/mapper/caos-data
cryptsetup close caos-data
reboot
```

3. 初始化 CA：

```bash
su -l -s /bin/sh caos
caos-ca init        # 设置根 CA 私钥口令（至少 12 个字符）
caos-ca verify
```

串口参数、LUKS header 备份与口令管理见 [docs/operations.md](docs/operations.md#首次启动)。

## 镜像布局

| 分区 | GPT 名称 / 文件系统 | 大小 | 内容 |
| --- | --- | --- | --- |
| p1 | `CAOSBOOT`，FAT32 ESP | 64 MiB | `\EFI\BOOT\BOOTX64.EFI`、`\EFI\BOOT\grub.cfg`、`\zImage` |
| p2 | `CAOSROOT`，squashfs | 128 MiB | 只读根文件系统 |
| p3 | `CAOSDATA`，构建时留空 | 128 MiB | 首次启动手工 LUKS2 格式化 |
| p4 | `CAOSPUBLIC`，FAT32 | 64 MiB | 与外界交换的唯一渠道：外部放入 CSR，内部放回签发结果与导出物（非 ESP） |

p3 不含 LUKS header，CA 私钥也不在镜像里。p4 是普通 Linux 数据分区（GPT 类型不是 ESP），构建时为空，不含任何 CA 私钥或证书；它是这台设备与外界交换数据的唯一渠道，运行时会承载 CSR、签发结果以及导出的终端私钥，因此按敏感介质管理。挂载选项与操作流程见 [docs/operations.md](docs/operations.md#交换分区caospublic)。布局与启动链细节见 [docs/design.md](docs/design.md#镜像布局与启动链)。

## caos-ca 日常命令

```bash
su -l -s /bin/sh caos                # CA 操作一律用 caos 用户
caos-ca issue --cn server.example --san server.example --san 192.0.2.10
caos-ca sign --csr /mnt/ca-public/requester.csr --out /mnt/ca-public/requester.crt
caos-ca list
caos-ca revoke --serial <serial>
caos-ca export <serial> /mnt/ca-public/<serial>.crt --key /mnt/ca-public/<serial>.key
caos-ca verify
caos-ca -V                           # 构建身份：<tag> Commit <hash> (<UTC 时间>)
```

`sign` 用申请方自带的 CSR 签发终端证书，私钥留在申请方；`export` 用 `--key` 把本机生成的终端私钥一并导出（证书单独导出时省略 `--key`）。

输出示例、数据目录契约与配置文件见 [docs/operations.md](docs/operations.md#日常操作)。

## 项目结构

```
project/
├── caos-ca/            # Rust 工程（caos-ca 源码）
├── caos-buildroot/     # Buildroot 外部树（BR2_EXTERNAL，Buildroot 源码零修改）
├── manage.sh           # 项目管理入口（解析 + 分发）
├── script/             # manage.sh 实现层（lib/ + commands/，见 script/README.md）
├── docs/               # 构建、部署、安全模型、设计、验收、排错文档
└── output/             # 构建输出（dl/ build/ images/ verification/）
```

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/build.md](docs/build.md) | 依赖、网络要求、构建阶段、产物、内核版本、CI 缓存 |
| [docs/operations.md](docs/operations.md) | 烧录、首次启动、日常操作、数据目录与配置 |
| [docs/security-model.md](docs/security-model.md) | 气隙契约、完整性、私钥保护、审计日志、运行期加固 |
| [docs/design.md](docs/design.md) | 镜像布局、启动链、Buildroot 定制、已知限制与加固路线 |
| [docs/verification.md](docs/verification.md) | 各项验收的复验方法 |
| [docs/troubleshooting.md](docs/troubleshooting.md) | 启动/加密/硬件故障排查 |
| [SECURITY.md](SECURITY.md) | 漏洞报告渠道与范围 |

## 已知限制（精选）

- **华硕部分机型无法启动**；USB 控制器/固件差异与长时间运行未系统性验证。
- **p3 必须首次手工格式化**，镜像与启动脚本都不会自动 `luksFormat`。
- **旧介质没有 `CAOSPUBLIC`**：`--keep` 只更新系统分区、不改 GPT；需要新分区时要备份 CAOSDATA 后全盘重写并恢复。
- **仅支持 x86_64 UEFI**（无 Legacy/CSM）；**Secure Boot 未签名**。
- **root console 密码默认为空**（Buildroot 默认）；生产需在构建时注入 root hash 或限制物理接触。
- **吊销列表是 JSON，不是 X.509 CRL**；无在线 CRL/OCSP，状态分发需离线流程。
- **没有常驻服务**：全部操作在物理 console 手动执行。

完整清单（含审计锚点、事务性、物理攻击面等）见 [docs/design.md](docs/design.md#已知限制)。

## 法律与许可

本项目原创代码、脚本、配置、补丁及文档采用 GPL-2.0-only，见 [LICENSE](./LICENSE)。镜像内的 Buildroot、Linux、GRUB、BusyBox、musl、util-linux、cryptsetup 等第三方组件按各自许可证授权；再分发镜像时须遵守相应版权与源码提供义务。本项目不提供超出 GPL-2.0 规定的保证。
