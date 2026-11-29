# 故障排查

| 现象 | 检查 |
| --- | --- |
| 无法从 SD 卡/U 盘启动 | 确认固件为 UEFI-only、已关闭 CSM/Secure Boot；确认 `dd` 写的是整盘而不是分区；在 Boot Menu 选择 `UEFI: <介质名>`；检查 p1 是否为 EFI System Partition 且包含 `\EFI\BOOT\BOOTX64.EFI` |
| 固件报 Secure Boot violation | 本镜像未签名；关闭 Secure Boot，或自行签名 GRUB/内核并管理密钥 |
| GRUB 找不到 `CAOSBOOT` 或 `grub.cfg` | 重新写盘；用 `validate-image.py` 检查 p1 类型、FAT32 卷标与 `\EFI\BOOT\grub.cfg` 是否存在（见 [verification.md](verification.md)） |
| 屏幕停在 `Booting ...`，但 U 盘灯已灭 | 先接串口并在 GRUB 选 `CAOS - Serial Console (115200)`：若串口已到 `caos login:`，说明系统已启动，缺的是本地 framebuffer console（确认内核 DRM/fbcon 选项，见 [verification.md](verification.md#内核配置)）。若串口停在 `Waiting for root device`，检查 USB 控制器/端口/存储设备 |
| 本地屏幕黑屏但串口正常 | 默认入口 `console=tty0` 依赖 DRM/fbcon；换 `CAOS - Serial Console` 入口操作。ASUS 相关见下文 |
| `cryptsetup` 报 `Cannot initialize crypto backend` / `Failed to set pbkdf parameters` | cryptsetup 用了 kernel/AF_ALG 后端，但 `CONFIG_NET=n` 下 AF_ALG 不存在；确认 `BR2_PACKAGE_LIBGCRYPT=y` 且 cryptsetup 配置为 `--with-crypto_backend=gcrypt`（见 [design.md](design.md#内核裁剪与-asus-兼容性)），再重建 |
| 串口无输出 | 115200 8N1；确认在 GRUB 选了 `CAOS - Serial Console (115200)` 入口（或命令行含 `console=ttyS0,115200`）；检查 ttyS0 电平/适配器 |
| 启动后没有 `/mnt/ca-data` | 查看 `S10caos-data` console 输出；确认 p3 已 LUKS2 格式化并 ext4（见 [operations.md](operations.md#首次格式化-caosdata)） |
| `caos-ca` 报时钟错误 | RTC 时间早于二进制构建时间；在固件设置或 console 设置正确时间后重试 |
| `su -s /bin/sh caos` 报 `su: can't set groups: Function not implemented` | `CONFIG_NET=n` 让 `socket(2)` 返回 `ENOSYS`，而 musl 的 `getgrouplist()` 只容忍 `EAFNOSUPPORT`。确认 `BR2_GLOBAL_PATCH_DIR` 生效、`output/build/musl-*/src/passwd/nscd_query.c` 含 `|| errno == ENOSYS`（见 [design.md](design.md#musl-nscd_query-补丁enosys-问题)），然后重建 |
| `id caos` 打印一长串错误/重复的组 ID | 同上：`getgrouplist()` 失败后 BusyBox 会打印未初始化的组数组，这个现象随 musl 补丁一起消失 |
| `caos-ca verify` 失败 | 先读具体错误；检查 CA 数据、审计链、证书/私钥权限和系统时间；不要继续签发直到修复 |
| `caos-ca` 报 `mlock` 失败 | 当前 `RLIMIT_MEMLOCK` 太小；在 init/服务环境提高 `ulimit -l`（建议至少 64 KiB） |

## ASUS 兼容性

华硕系列部分机型存在启动兼容性问题（已知限制见 [design.md](design.md#已知限制)），曾观察到的症状：

- 停在 `Booting ...`；
- `snd_hda_intel` 超时、`mei_me` 反复复位；
- xHCI 报 `Error while assigning device slot ID: Command Aborted` 或 `Max number of devices this xHCI host supports is 64`。

已做的定向裁剪：内核关闭 `CONFIG_SOUND`、`CONFIG_INTEL_MEI`、`CONFIG_DRM_I915`（CA 设备不需要音频、ME、GPU 驱动；本地显示由 simpledrm + fbcon 提供）。

排查建议：

- 先接串口交叉验证：若串口已到 `caos login:`，系统其实已启动，问题只在本地显示链路；
- 出现 xHCI slot/port 错误时**不要**禁用 `USB_XHCI_HCD`/`USB_STORAGE`（rootfs 就在 U 盘上）；优先换后置 USB 2.0 端口（避免前面板 hub/USB-C 转接）、更新或重置 BIOS；
- `nomodeset`、`noapic` 只作最后手段：`nomodeset` 会让 framebuffer console 失效，`noapic` 会破坏现代 xHCI/MSI 环境，不应作为默认启动参数。
