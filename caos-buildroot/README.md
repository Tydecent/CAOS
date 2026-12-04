# caos-buildroot/ — Buildroot 外部树（BR2_EXTERNAL）

CAOS 镜像的全部 Buildroot 定制都在本目录，Buildroot 源码树零修改。构建入口是 `./manage.sh build`；定制取舍见 [docs/design.md](../docs/design.md#buildroot-定制要点)。

## 在构建流程中的位置

`./manage.sh build`（实现见 [script/README.md](../script/README.md)）的 Stage 2/3 以 `BR2_EXTERNAL` 方式调用 Buildroot，等价于：

```bash
# Buildroot 源码树内执行（默认 ../buildroot-2026.08.1，--buildroot 可改）
BR2_DL_DIR=<项目>/output/dl make O=<项目>/output BR2_EXTERNAL=<项目>/caos-buildroot caos_defconfig  # Stage 2
BR2_DL_DIR=<项目>/output/dl make O=<项目>/output BR2_EXTERNAL=<项目>/caos-buildroot -j 8           # Stage 3
```

- `external.desc` 的 `name: CAOS` 决定路径变量 `BR2_EXTERNAL_CAOS_PATH`，defconfig 与各脚本用它引用本目录文件。
- `board/caos/rootfs-overlay/usr/bin/caos-ca` 由 Stage 1 的 Rust 构建复制进来，是构建产物（不入 git）；`post-build.sh` 在打包前校验它存在且为静态链接。
- `board/caos/validate-image.py` 不是构建钩子，由 Stage 4 `./manage.sh verify` 调用。

## 目录结构

```text
caos-buildroot/
├── external.desc            # 外部树名称（CAOS）与描述
├── external.mk              # package/*/*.mk 包含点（当前无自定义包）
├── Config.in                # BR2_EXTERNAL 的 Config.in 入口（当前无自定义选项）
├── configs/
│   └── caos_defconfig       # 配置总入口：工具链、内核、GRUB、包选择、钩子与 overlay 路径
└── board/caos/
    ├── linux.fragment       # 内核策略片段（CONFIG_NET=n、存储/控制台驱动、内核加固）
    ├── busybox.fragment     # 移除全部网络 applet 的 BusyBox 片段
    ├── users.txt            # caos 用户：UID/GID 1000，home /mnt/ca-data，禁止直接登录
    ├── grub-builtin.cfg     # 嵌入 BOOTX64.EFI：按 FAT 卷标 CAOSBOOT 定位 ESP
    ├── grub.cfg             # ESP 上的启动菜单（本地 console / 串口 115200 两项）
    ├── genimage.cfg         # GPT 布局：CAOSBOOT/CAOSROOT/CAOSDATA/CAOSPUBLIC
    ├── post-build.sh        # 钩子 1：权限固化 + 气隙政策检查
    ├── post-fakeroot.sh     # 钩子 2：属主落盘、删除 /etc/network
    ├── post-image.sh        # 钩子 3：生成 boot.vfat/public.vfat，genimage 组出 sdcard.img
    ├── validate-image.py    # sdcard.img 布局复验器（解析 GPT/MBR/FAT，不信任 genimage 配置）
    ├── patches/
    │   └── musl/            # 全局补丁：nscd ENOSYS（背景见 docs/design.md）
    └── rootfs-overlay/      # 叠加进 rootfs 的文件
        ├── etc/fstab        # 只读根 + tmpfs；CAOSDATA 不入 fstab
        ├── etc/inittab      # BusyBox init：sysinit、ttyS0/tty1 getty、关机流程
        ├── etc/init.d/S10caos-data  # 定位并解锁 LUKS2 CAOSDATA、挂载到 /mnt/ca-data
        ├── etc/init.d/S20caos-ca    # 创建 /run/caos-ca，启动前以 caos 用户跑 caos-ca verify
        ├── etc/caos-ca/config.toml  # caos-ca 只读配置（ca_name/data_dir/runtime_dir）
        └── etc/motd、etc/profile    # 登录提示与 shell 环境
```

## 构建钩子

Buildroot 依次执行三个钩子（路径在 `configs/caos_defconfig` 注册）：

1. **`post-build.sh`**（打包前，普通用户）——固化定制文件权限，校验 `/usr/bin/caos-ca` 存在且静态链接、`config.toml` 契约值，拒绝 rootfs 中出现网络命令（ssh/curl/wget/ip/ifconfig/ping/nc 等）或网络 init 脚本。
2. **`post-fakeroot.sh`**（fakeroot 内）——校验 caos 用户 UID/GID 1000，设置属主（`caos-ca` 归 root、`/mnt/ca-data` 归 caos、`config.toml` 0444、`/etc/shadow` 0600），删除 `etc/network`。
3. **`post-image.sh`**（镜像生成后）——制作 64 MiB FAT32 ESP（卷标 `CAOSBOOT`）和空的 64 MiB FAT32 `CAOSPUBLIC` 卷，用 mtools 填充 ESP（`\EFI\BOOT\BOOTX64.EFI`、`grub.cfg`、`\zImage`），再按 `genimage.cfg` 组出 `sdcard.img`。无需 root 权限，不挂载任何镜像。

## 分区与启动契约

GPT 分区名和 FAT 卷标是跨文件契约，改布局时相关文件要同步：

| 名称 | 依赖方 |
| --- | --- |
| `CAOSBOOT`（FAT 卷标） | `grub-builtin.cfg` 的 `search --label` 定位 ESP |
| `CAOSROOT`（PARTLABEL） | `grub.cfg` 内核参数 `root=PARTLABEL=CAOSROOT` |
| `CAOSDATA`（PARTLABEL） | `S10caos-data` 定位待格式化的 LUKS2 分区 |
| `CAOSPUBLIC`（PARTLABEL + 卷标） | 操作员手动挂载，与外界交换 CSR、签发结果与导出物 |

完整布局与启动链见 [docs/design.md](../docs/design.md#镜像布局与启动链)。

## 常见修改

- **内核**：配置片段改 `board/caos/linux.fragment`（合并到上游 x86_64 defconfig）；内核版本改 `caos_defconfig` 的 `BR2_LINUX_KERNEL_CUSTOM_VERSION_VALUE`。
- **BusyBox applet**：`board/caos/busybox.fragment`。
- **目标包增删**：`caos_defconfig`。气隙契约不允许网络用户态进入镜像：defconfig 的 keep-out 清单、`busybox.fragment` 与 `post-build.sh` 的拒绝名单需同步维护。
- **rootfs 文件**：放 `board/caos/rootfs-overlay/`；属主/权限在 `post-fakeroot.sh` 固化，在 `post-build.sh` 校验。
- **补丁**：`board/caos/patches/<package>/`（由 `BR2_GLOBAL_PATCH_DIR` 自动按包应用）。现有 musl 补丁见 [docs/design.md](../docs/design.md#musl-nscd_query-补丁enosys-问题)。
- **镜像布局**：`genimage.cfg`、`post-image.sh`、`validate-image.py` 三处同步改。`validate-image.py` 校验的是磁盘结构而非 genimage 配置，布局变化必须跟上，否则 `manage.sh verify` 失败。
- **启动菜单**：改 `grub.cfg`（部署在 ESP 上的普通文件）；`grub-builtin.cfg` 只负责按卷标找 ESP，一般不动。

## 相关文档

| 文档 | 内容 |
| --- | --- |
| [docs/build.md](../docs/build.md) | 构建依赖、阶段与产物 |
| [docs/design.md](../docs/design.md) | 定制取舍、musl 补丁、内核裁剪、已知限制 |
| [docs/verification.md](../docs/verification.md) | 各项验收的复验方法 |
| [script/README.md](../script/README.md) | manage.sh 命令、状态目录与分层约束 |
