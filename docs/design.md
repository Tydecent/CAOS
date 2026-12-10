# 设计与决策

本章记录镜像布局、启动链与 Buildroot 定制的设计取舍，以及完整的已知限制清单。使用方法见 [operations.md](operations.md)，构建方法见 [build.md](build.md)。

## 镜像布局与启动链

`output/images/sdcard.img` 使用标准 GPT。GPT 按规范在 LBA 0 写一个仅含 `0xEE` 保护项的保护性 MBR；前 440 字节没有引导代码、没有 active 分区，也不安装 SYSLINUX 或 BIOS MBR 引导代码。p1 的 GPT 类型是 EFI System Partition（`C12A7328-F81F-11D2-BA4B-00A0C93EC93B`），不是普通 FAT 基本数据分区。

| 分区 | GPT 名称 / 文件系统 | 大小 | 内容 |
| --- | --- | --- | --- |
| p1 | `CAOSBOOT`，FAT32 ESP | 64 MiB | `\EFI\BOOT\BOOTX64.EFI`、`\EFI\BOOT\grub.cfg`、`\zImage` |
| p2 | `CAOSROOT`，squashfs | 64 MiB | 只读根文件系统 |
| p3 | `CAOSDATA`，初始为空 | 128 MiB | 构建时留空，首次启动手工 LUKS2 格式化 |
| p4 | `CAOSPUBLIC`，FAT32 | 64 MiB | 构建时为空，承载 CSR 与签发结果（公开证书），不含私钥（普通数据分区，非 ESP） |

启动链：UEFI 固件通过可移动介质默认路径 `\EFI\BOOT\BOOTX64.EFI` 启动 GRUB；GRUB 用嵌入脚本按 FAT 卷标 `CAOSBOOT` 找到 ESP，再执行 `/EFI/BOOT/grub.cfg`。内核在 ESP 根目录，由 GRUB 的 `linux` 命令通过 Linux boot protocol 装载（不需要把 `bzImage` 当作 EFI 可执行文件启动）。

当前 `grub.cfg` 提供两个菜单项（`timeout=10`），区别只在 console 参数：

```text
# CAOS - Local Console
console=tty0 root=PARTLABEL=CAOSROOT rootfstype=squashfs ro rootwait

# CAOS - Serial Console (115200)
console=ttyS0,115200 root=PARTLABEL=CAOSROOT rootfstype=squashfs ro rootwait
```

p3 在镜像构建阶段不运行 `luksFormat`，`S10caos-data` 也不会自动格式化；LUKS header 与 CA 私钥都不在 `sdcard.img` 中。`S10caos-data` 依靠 GPT 标签 `CAOSDATA` 定位 p3。

p4 `CAOSPUBLIC` 是普通 Linux 文件系统类型的数据分区（`0FC63DAF-...`），不是 EFI System Partition，固件不会把它当作启动路径。构建阶段用 `mkfs.vfat -F 32 -n CAOSPUBLIC` 生成 64 MiB 空 FAT32 卷，GPT 名称与 FAT 卷标都为 `CAOSPUBLIC`。镜像中不放入任何 CA 私钥或证书；p4 是这台设备与外界交换数据的唯一渠道：外部把 CSR 放进来，内部把签发结果与 `export` 导出的证书放回去，分区上不出现任何私钥，与 Linux swap 交换空间无关。系统不自动挂载 p4，操作员按 [operations.md](operations.md#交换分区caospublic) 手动挂载。

## Buildroot 定制要点

- `BR2_EXTERNAL=caos-buildroot`；Buildroot 源码树零修改，下载目录 `BR2_DL_DIR` 与输出 `O=output/` 都指向项目内。
- `BusyBox init`，不使用 systemd/openrc。
- 只读 squashfs 根文件系统；`/run`、`/tmp`、`/dev/shm` 使用 tmpfs，不做 rootfs 的 rw remount。
- `caos` 用户：UID 1000、GID 1000、home `/mnt/ca-data`、shell `/bin/sh`，密码字段为 `*`（禁止直接登录），通过 `su` 从 root 切换（`users.txt` 定义）。
- 启动脚本：
  - `S10caos-data`：定位 LUKS2 分区、交互解锁、挂载 ext4、`chown caos:caos`、console 引导首次格式化；
  - `S20caos-ca`：创建 `/run/caos-ca`，以 `caos` 用户执行启动前 `caos-ca verify`；未初始化或数据未挂载时只打印指引，不阻塞启动。
- 没有常驻 daemon：`caos-ca` 是手动 CLI，`S20caos-ca` 的职责只是启动前校验并退出。
- `genimage.cfg` 只生成标准 GPT（`partition-table-type = "gpt"`），GPT 名称提供 `CAOSROOT`/`CAOSDATA`/`CAOSPUBLIC` 定位依据，p4 使用 Linux 数据分区类型。
- `post-image.sh` 生成两个 FAT32 卷：ESP `boot.vfat` 与空的 `public.vfat`（卷标 `CAOSPUBLIC`）；两者都在 genimage 运行前准备好。
- `board/caos/validate-image.py` 独立解析 GPT 头、主/备份分区数组、保护性 MBR、ESP 与 CAOSPUBLIC 的 FAT32 标签/大小、CAOSPUBLIC 空白状态和 CAOSDATA 空白状态，由 `manage.sh verify` 调用（复验方法见 [verification.md](verification.md)）。
- `BR2_GLOBAL_PATCH_DIR=board/caos/patches`：目前只有一个 musl 补丁（见下节），补丁留在外部树内，Buildroot 源码树依旧零修改。

## musl `nscd_query` 补丁（ENOSYS 问题）

`CONFIG_NET=n` 不只是"没有网卡"：`net/socket.c` 整个不参与编译，`socket`/`connect`/`socketpair` 等系统调用统一返回 `ENOSYS`。musl 的 `getgrouplist()` 会先通过 AF_UNIX socket 询问 nscd，失败时才回退到 `/etc/group`；musl 1.2.6 的 `__nscd_query()` 只把 `EAFNOSUPPORT` 当作"没有 nscd"，于是 `ENOSYS` 被当成硬错误，`initgroups()` 随之失败，BusyBox `su` 报 `su: can't set groups: Function not implemented`，`id caos` 也会打印一串错误的组（症状与处置见 [troubleshooting.md](troubleshooting.md)）。

修复方式是给 musl 打一个最小补丁，让 `ENOSYS` 与 `EAFNOSUPPORT` 等价处理：

```text
board/caos/patches/musl/0001-nscd_query-treat-ENOSYS-as-no-nscd.patch
-       if (errno == EAFNOSUPPORT) {
+       if (errno == EAFNOSUPPORT || errno == ENOSYS) {
```

`manage.sh verify` 会检查最终参与构建的 musl 源码确实带有这一行。

## 内核裁剪与 ASUS 兼容性

`CONFIG_NET=n` 不会导致本配置中任何目标包编译失败。为满足气隙契约仍主动去除了两类网络用户态内容：Buildroot 默认选中的 `ifupdown-scripts`（defconfig 显式关闭），以及 BusyBox 中 `ip`/`ifconfig`/`ping`/`wget`/`nc`/`route`/`telnet`/`tftp`/DHCP/DNS 等 applet（`busybox.fragment` 关闭）。`post-build.sh` 还会在镜像层拒绝上述网络命令。

针对 ASUS 系列部分机型的启动问题，内核关闭 `CONFIG_SOUND`、`CONFIG_INTEL_MEI`、`CONFIG_DRM_I915`——CA 设备不需要音频、ME 或 3D/GPU 驱动，本地显示由 `simpledrm` + fbcon 提供（`CONFIG_DRM_FBDEV_EMULATION`/`CONFIG_DRM_SIMPLEDRM`/`CONFIG_FRAMEBUFFER_CONSOLE`，`CONFIG_FB` 仍为 `n`）。`nomodeset`、`noapic` 一类参数只作最后手段：`nomodeset` 会让 framebuffer console 失效，`noapic` 会破坏现代 xHCI/MSI 环境。硬件症状与处置见 [troubleshooting.md](troubleshooting.md#asus-兼容性)。

`CONFIG_NET=n` 还有一个隐蔽影响：cryptsetup 的 kernel crypto backend 依赖 AF_ALG（`socket(AF_ALG)`），在网络栈不存在时初始化失败（`Cannot initialize crypto backend`）。因此 defconfig 增加 `BR2_PACKAGE_LIBGCRYPT=y`，cryptsetup 配置为 `--with-crypto_backend=gcrypt`；内核侧 `CONFIG_DM_CRYPT`/`CONFIG_CRYPTO_AES`/`CONFIG_CRYPTO_XTS` 负责挂载后的 dm-crypt 数据路径。

## 已知限制

1. **真机验证范围。** 已在 QEMU/OVMF 完成 UEFI 启动与 LUKS2 全流程验证，并在多数真实硬件上启动成功；已知华硕部分机型无法启动（见 [troubleshooting.md](troubleshooting.md#asus-兼容性)）。USB 控制器/固件差异与长时间运行尚未系统性验证。
2. **p3 必须首次手工格式化。** 镜像构建阶段和 `S10caos-data` 都不会自动调用 `luksFormat`。不做这一步系统仍可启动，但没有 CA 数据分区可用。
3. **仅支持 x86_64 UEFI，无 Legacy/CSM 回退。** 不含 BIOS 引导代码、SYSLINUX/extlinux 或 hybrid MBR 启动项。UEFI Secure Boot 未配置签名：测试/部署时需关闭 Secure Boot，或自行完成 GRUB 与内核的签名及密钥管理。部分固件若不自动使用可移动介质默认路径，需在一次性启动菜单中手工选择 `UEFI: <介质名>`。
4. **Console root 密码默认空。** 这是 Buildroot 默认行为。根文件系统只读，运行时 `passwd` 不能持久保存；生产镜像应在构建时通过 `BR2_TARGET_GENERIC_ROOT_PASSWD` 设置 root hash，或限制物理接触并用机柜锁/受控维护流程。当前镜像的 `/etc/motd` 和 `S20caos-ca` 会打印警告。
5. **没有常驻服务。** 不提供远程/网络接口；证书操作需要在物理 console 上手动执行。这是气隙设计，但也意味着没有 API/自动化。
6. **吊销列表是 JSON，不是 X.509 CRL。** 消费方不能直接把 `revoked.json` 当作 PKIX CRL 使用；需要配套的离线分发/集成工具。
7. **根私钥解密工具未暴露到 CLI。** 根私钥在 `init` 之后保持加密归档；日常签发只使用中间 CA。若需要根 CA 离线签发/恢复，需要另外实现受控的解封与签名流程。
8. **审计链和完整性清单没有外部锚点。** 拥有数据分区写权限的攻击者可以同时重构链/清单；需要将审计 tip 和校验摘要定期带到独立可信介质（见 [security-model.md](security-model.md)）。
9. **无网络意味着无法在线发布 CRL/OCSP。** 证书/吊销状态的分发必须采用离线流程。
10. **物理攻击面。** 没有 TPM、Secure Boot、机箱防拆或内存加密；LUKS 只保护关机状态的数据分区，解锁后 root 用户可访问中间 CA 私钥。
11. **根私钥存档格式为本项目自定义的加密封装。** 要恢复根私钥必须实现对应解封逻辑或用同样参数自行解密；当前 CLI 没有提供命令。
12. **没有做过性能/并发压力测试。** 审计追加前会全量校验链，超大日志下签发/吊销会变慢。
13. **初始化/签发/吊销不是跨文件事务。** 磁盘写满、断电或权限错误发生在多文件更新之间时，可能留下部分已写文件或清单/审计不一致；`verify` 会检测出来，但恢复通常需要人工清理/恢复备份。
14. **旧介质不会自动获得 `CAOSPUBLIC`。** `flash --keep` 只重写 CAOSBOOT/CAOSROOT，保持原 GPT 不变，因此 3 分区介质升级后仍没有 p4。需要新分区时必须备份 CAOSDATA、用 `--erase` 整盘重写，再恢复数据；p3 的偏移和大小在新布局中未变，可原样备份/恢复 LUKS 容器（步骤见 [operations.md](operations.md#旧介质升级与-caospublic)）。
15. **`CAOSPUBLIC` 未加密。** p4 未加密，但只承载 CSR 与公开证书，不含私钥。FAT32 不提供访问控制或审计，保护依赖挂载选项（`uid/gid=1000`、`umask=0077`）、介质的物理管控和用完即清理；不要在该分区保存 CA 私钥、LUKS 口令或根私钥口令。

## 后续加固方向（未实现）

- **AppArmor/SELinux profile**：把 `caos-ca` 限制为只读 `/etc/caos-ca`、读写 `/mnt/ca-data/db` 与 audit、读写 `/run/caos-ca`，封堵库加载与任意路径访问。
- **HSM / PKCS#11**：把根 CA 和中间 CA 私钥移入 HSM，私钥永不出硬件；Rust 侧改用 PKCS#11 签名后端，并保留同样的审计哈希链。
- **双人控制**：签发/吊销需要两名操作员各自输入因子（例如 LUKS key slot + HSM PIN + 审批口令），或使用离线审批清单和二次签名。
- **可验证审计锚定**：定期把 `audit.jsonl` 的链尾哈希签名后写入独立 WORM 介质或纸质日志。
- **启动完整性**：UEFI Secure Boot + TPM measured boot；把 LUKS 解锁绑定 TPM PCR。
- **Root console 收紧**：移除空口令 root shell，把 root 密码 hash 固化到镜像并在受控构建时注入。
- **离线 CRL/OCSP 分发**：生成并签名 X.509 CRL，提供离线介质复制与消费方校验工具。
- **密钥生命周期自动化**：中间 CA 轮换、证书到期提醒、LUKS key slot 轮换和 header 备份核验。
- **可复现构建与供应链**：固定 Cargo.lock、Buildroot tag、源码哈希、SBOM、签名镜像与构建环境证明。
- **更严格的时钟**：离线 RTC 漂移审计、启动时人工确认时间、防回拨策略；目前依赖固件 RTC 和编译期下限。
