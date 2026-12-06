# 部署与日常操作

## 烧录

> **警告：写错设备会覆盖该磁盘上的数据。** 擦除模式会重写整盘；烧录前用 `lsblk` 核对设备名、容量和型号，并备份证书数据。

镜像大小约 321 MiB。烧录命令要求传入**整盘设备**，不要指定 `/dev/sdX1` 这类分区：

```bash
lsblk -o NAME,SIZE,MODEL,TRAN
sudo ./manage.sh flash /dev/sdX                          # 交互模式
sudo ./manage.sh flash /dev/sdX --image out.img --erase --yes   # 非交互
sudo ./manage.sh flash /dev/sdX --keep                   # 只更新系统分区
sudo ./manage.sh flash /dev/sdX --dry-run                # 只打印 dd 命令
```

默认使用 `output/images/sdcard.img`，可用 `--image PATH` 指定其他镜像。检测到已有 `CAOSDATA` 证书数据分区时，会询问保留、擦除或取消（`--keep`/`--erase` 可跳过交互）：

- **保留**：只更新 ESP 和根文件系统，GPT、CAOSDATA 与 CAOSPUBLIC 都不会被写入；
- **擦除**：重写整盘并清空 CAOSDATA。

`--keep` 不修改 GPT。目标介质如果是旧的三分区布局（没有 `CAOSPUBLIC`），命令会明确提示：本次只更新 CAOSBOOT/CAOSROOT，p4 不会出现。要让旧介质获得 `CAOSPUBLIC`，按[旧介质升级与 CAOSPUBLIC](#旧介质升级与-caospublic) 操作。命令还会要求再次输入目标设备路径确认（`--yes` 跳过；非交互模式必须显式提供 `--keep|--erase` 与 `--yes`）。烧录后安全弹出介质再拔出。

目标盘或其分区仍处于挂载状态时，命令不会直接写入：

- **交互模式**会列出挂载设备和挂载点，询问是否尝试正常卸载；拒绝则退出且不写入，同意后按安全顺序逐个正常卸载并复查，确认全部卸载后才继续。卸载失败或复查仍有挂载时会停止，并提示检查占用进程或手动卸载。
- **非交互模式和 `--yes`** 不会自动卸载，发现挂载会直接拒绝，需先手动卸载后重试。`--yes` 只跳过设备路径确认，不代表授权卸载。
- **`--dry-run`** 不卸载、不询问；发现挂载时报告挂载状态并拒绝执行。

卸载只针对目标盘及其分区/子设备实际对应的挂载点，使用普通 `umount`，不使用强制或 lazy 选项。手动卸载示例：

```bash
lsblk -o NAME,SIZE,MOUNTPOINTS /dev/sdX
sudo umount /dev/sdX1          # 也可按 lsblk 显示的挂载点执行
```

### 旧介质升级与 CAOSPUBLIC

新镜像的 p3 仍是 128 MiB，但 p2 缩小后其起始偏移从 193 MiB 前移到 129 MiB，p4 追加在 p3 之后。因此无法在保留 CAOSDATA 的同时只追加分区：`--keep` 刻意不重写 GPT，旧介质继续使用 3 分区布局，系统更新不受影响，但不会有 `CAOSPUBLIC`。

需要 `CAOSPUBLIC` 时，在**离线且已备份**的前提下执行整盘迁移：

1. 在可信主机上备份整个 p3（LUKS header 和数据都在其中）：

   ```bash
   sudo dd if=/dev/sdX3 of=caosdata-backup.img bs=4M status=progress conv=fsync
   sha256sum caosdata-backup.img
   ```

2. 用新镜像整盘重写（**会擦除目标盘现有内容**）：

   ```bash
   sudo ./manage.sh flash /dev/sdX --erase --yes
   ```

3. 把备份原样写回新布局的 p3（仍是 `/dev/sdX3`，大小不变；偏移已前移，按设备路径写入即可）：

   ```bash
   sudo dd if=caosdata-backup.img of=/dev/sdX3 bs=4M status=progress conv=fsync
   sync
   ```

4. 启动后确认 `blkid -t PARTLABEL=CAOSDATA -o device` 指向 p3，并照常输入 LUKS passphrase；`caos-ca verify` 应通过。

备份镜像包含完整的 LUKS 容器，必须按敏感数据处理（加密保存、限制访问），不要与 passphrase 放在一起。没有可验证备份时不要执行第 2 步；`--erase` 之后无法从介质本身恢复旧 CAOSDATA。

### 启动要求

- 仅支持 **x86_64 UEFI**：目标机需关闭 Legacy/CSM（或设置 UEFI-only），从这张 GPT 介质的 ESP 启动。
- 固件应识别标准可移动介质路径 `\EFI\BOOT\BOOTX64.EFI`；不同厂商固件通常在启动菜单中显示为 `UEFI: <介质名>`，若默认启动顺序没有选中它，在一次性 Boot Menu 中手工选择或加入启动顺序。
- **UEFI Secure Boot 未签名**：测试/部署时需在固件中关闭 Secure Boot，或自行完成签名与密钥管理（已知限制，见 [design.md](design.md#已知限制)）。
- 镜像没有 BIOS、PXE 或网络启动路径。

## 首次启动

### Console 选择

GRUB 菜单提供两个入口（`timeout=10`）：

| 菜单项 | 内核 console | 用途 |
| --- | --- | --- |
| `CAOS - Local Console` | `console=tty0` | 本地屏幕（UEFI GOP framebuffer + fbcon） |
| `CAOS - Serial Console (115200)` | `console=ttyS0,115200` | 串口终端 |

启动日志与 LUKS 口令提示出现在**所选入口的 console** 上；请在对应终端输入首次解锁口令。登录 getty 在 `tty1` 与 `ttyS0` 上都常驻，进入系统后两者均可操作。

串口参数：**115200 8N1**，无流控，vt100。Linux 主机上可使用：

```bash
# 例：USB 串口适配器
sudo picocom -b 115200 /dev/ttyUSB0
# 或
sudo screen /dev/ttyUSB0 115200
```

### 首次格式化 CAOSDATA

p3 在镜像中是空分区。首次启动时 `/etc/init.d/S10caos-data` 检测到没有 LUKS header，会在 console 上打印指引并继续启动（不会自动格式化，避免误毁数据）：

```text
CAOS[data]: CAOSDATA at /dev/sda3 is not LUKS2-formatted yet.
CAOS[data]: The image intentionally ships an empty partition. ...
CAOS[data]:   cryptsetup luksFormat --type luks2 --label CAOSDATA /dev/sda3
CAOS[data]:   cryptsetup luksOpen /dev/sda3 caos-data
CAOS[data]:   mkfs.ext4 -L CAOS-DATA /dev/mapper/caos-data
CAOS[data]:   cryptsetup close caos-data
CAOS[data]:   reboot
```

先确认 p3 设备名（依硬件为 `/dev/sda3`、`/dev/mmcblk0p3`、`/dev/nvme0n1p3` 等）：

```bash
# 已登录 root console 后
blkid -L CAOSDATA 2>/dev/null || true
blkid -t PARTLABEL=CAOSDATA -o device
lsblk
```

首次格式化（**会擦除 p3 全部内容**，先确认设备名）：

```bash
# 把 /dev/sdX3 替换成上面确认的 CAOSDATA 分区
cryptsetup luksFormat --type luks2 --label CAOSDATA /dev/sdX3
cryptsetup luksOpen /dev/sdX3 caos-data
dmsetup mknodes                     # 镜像无 udev；重建 /dev/mapper 便捷链接
mkfs.ext4 -L CAOS-DATA /dev/mapper/caos-data
cryptsetup close caos-data
reboot
```

重启后 S10 会提示输入 LUKS passphrase，打开映射器并挂载 `/mnt/ca-data`，然后执行：

```text
chown caos:caos /mnt/ca-data
chmod 0700 /mnt/ca-data
```

如果 `luksFormat` 已完成但还没有 ext4，S10 会提示执行 `mkfs.ext4`，仍然不会自动格式化。镜像使用 devtmpfs 而没有 udev，`cryptsetup` 打开映射后 S10 会调用 `dmsetup mknodes`；如果 `/dev/mapper/caos-data` 仍不存在，会按 sysfs 中的 dm 名称回退到 `/dev/dm-N`。格式化并重启后，**每次启动**都会在 getty 出现前要求输入 LUKS passphrase；这是有意设计，系统没有网络远程解锁路径。

### 备份 LUKS header

在任意可信主机上把 p3 设备/镜像接入后执行；**不要和 CA 数据放在同一介质**：

```bash
cryptsetup luksHeaderBackup /dev/sdX3 \
  --header-backup-file caosdata-luks-header-$(date +%Y%m%d).img
chmod 0600 caosdata-luks-header-*.img
```

LUKS header 损坏或丢失时，单独的 passphrase 无法恢复数据。之后增加/删除 key slot 都会改变 header，应重新备份。不要把 header 备份与 LUKS passphrase 一起存放。

### 初始化 CA

root 登录后切换到专用的 `caos` 用户（该用户没有可直接登录的密码）：

```bash
su -l -s /bin/sh caos
caos-ca init
```

`init` 会交互式要求输入并确认根 CA 私钥口令（至少 12 个字符），然后：

1. 用 CSPRNG 生成根 CA 和中间 CA 的 P-256 密钥对；
2. 根 CA 自签名，中间 CA 由根 CA 签发；
3. 用 Argon2id（64 MiB、3 iterations、1 lane）派生密钥，ChaCha20-Poly1305 加密根私钥；
4. 将根私钥密文、中间 CA 证书/私钥、元数据与吊销列表写入 `/mnt/ca-data/db/`；
5. 创建 `/mnt/ca-data/audit/audit.jsonl` 并写入 genesis 之后的 `init` 记录。

成功后终端会打印根/中间序列号、证书和密钥路径。建议立刻执行 `caos-ca verify`。

#### 口令管理建议

- **LUKS passphrase 与根 CA 密钥口令必须不同。**
- 根 CA 口令使用高熵短语（建议 6 个以上随机词或 20+ 随机字符），只保存在离线位置（纸质密封、密码保险柜、离线密码管理器），不要写进数据分区、镜像、shell 历史或本仓库。
- 中间 CA 私钥只在已解锁的 LUKS2 数据分区中；设备关机后数据分区处于加密状态。
- 把**加密后的 `root-ca.key.enc`、`root-ca.crt`、`intermediate-ca.crt` 和 LUKS header 备份**分别保存到离线介质。根私钥密文与口令分开保管。
- 本工具不做口令托管：忘记根 CA 口令 = 无法解开归档的根私钥；忘记 LUKS passphrase 且 header/密钥丢失 = CA 数据不可恢复。

## 日常操作

所有日常命令都以 `caos` 用户执行：

```bash
# 从 root console
su -l -s /bin/sh caos

# 工具默认读取 /etc/caos-ca/config.toml
caos-ca --help

# 查看版本（-V 与 --version 等价，不需要可读的数据分区或配置文件）
caos-ca -V
```

`-V`/`--version` 输出构建身份，格式为 `<Git Tag> Commit <7 位提交哈希> (<构建时间>)`：

```text
caos-ca v0.1.0 Commit c33f14a (2026-11-03T15:17:31Z)
```

- 构建时 `HEAD` 上有 Git tag 才输出 tag，否则整段省略；
- 源码树没有 Git 元数据（例如从导出源码包构建）时省略 `Commit <hash>`；
- 构建时间始终输出，为 `build.rs` 记录的 UTC 时间（RFC 3339）。

### 数据目录契约（固定）

```
/mnt/ca-data/db/
├── root-ca.crt                     # 根 CA 证书
├── root-ca.key.enc                 # 根私钥（Argon2id + ChaCha20-Poly1305，0600）
├── intermediate-ca.crt             # 中间 CA 证书
├── intermediate-ca.key             # 中间私钥（LUKS2 内，0600，明文 PEM）
├── metadata.json                   # CA/签发记录（0600）
├── revoked.json                    # 吊销列表（0600）
├── integrity.json                  # CA 文件 SHA-256 完整性清单（0600）
└── issued/
    ├── <32-hex-serial>.crt
    └── <32-hex-serial>.key         # 仅本机生成密钥的证书（key_source = ca）
/mnt/ca-data/audit/audit.jsonl      # append-only JSONL 审计日志（0600）
/etc/caos-ca/config.toml            # 只读配置（0444）
/run/caos-ca/                       # tmpfs：锁文件与启动校验日志
```

`metadata.json` 的每条签发记录带 `key_source` 字段：`ca` 表示密钥由本机生成、`issued/<serial>.key` 存在；`csr` 表示证书由 CSR 签发，私钥在申请方手里，本机没有对应 `.key`。缺少该字段的旧记录按 `ca` 处理。

### 交换分区（CAOSPUBLIC）

p4 是镜像自带的 64 MiB FAT32 数据分区，GPT 名称和 FAT 卷标都是 `CAOSPUBLIC`。它不是 ESP，系统**不会自动挂载**，由 root 手动挂载。它是这台设备与外界交换数据的唯一渠道：外部把 CSR 放进来，内部把签发结果和 `export` 的导出物放回去。

FAT32 未加密、不承载 Unix 权限，因此这个分区按敏感介质管理：

- 只放 CSR、签发结果和 `export` 的导出物；不要放 CA 私钥、LUKS 口令或根私钥口令；
- 挂载选项用 `uid/gid=1000` 与 `umask=0077`，把可见范围限制在 `caos` 用户；
- 介质离开设备前删除已取走的私钥文件，卸载后再拔出。

```bash
# root console：先识别分区（依硬件为 /dev/sda4、/dev/mmcblk0p4 等）
blkid -t PARTLABEL=CAOSPUBLIC -o device
# 若 PARTLABEL 查询不可用，可退回文件系统卷标
blkid -L CAOSPUBLIC 2>/dev/null || true

mkdir -p /mnt/ca-public
mount -t vfat -o rw,nodev,nosuid,noexec,uid=1000,gid=1000,umask=0077 /dev/sdX4 /mnt/ca-public
```

挂载选项把分区属主映射为 `caos`（UID/GID 1000），并以 `0700` 遮蔽其他用户，因此 `caos-ca sign` 与 `caos-ca export` 可以直接写入。FAT32 不保存文件的 `0600`/`0644` 权限位，导出私钥的保密性由挂载选项和物理管控承担。操作完成后先 `sync` 再卸载，避免 FAT 元数据未落盘：

```bash
sync
umount /mnt/ca-public
```

如果目标机不挂载 p4，也可以把整个介质接到离线工作站读写该 FAT32 分区；不要在未备份的情况下格式化它。

### 签发

```bash
caos-ca issue --cn server.example --san server.example --san 192.0.2.10
```

输出示例：

```text
Certificate issued.
  serial:       1d7f6fffa85b6370d3f51c16f95fbed2
  expires:      2027-10-31T06:19:12.516335279Z
  certificate:  /mnt/ca-data/db/issued/1d7f6fffa85b6370d3f51c16f95fbed2.crt
  private key:  /mnt/ca-data/db/issued/1d7f6fffa85b6370d3f51c16f95fbed2.key
```

- `--san` 可重复，支持 DNS 名称或 IP 地址；没有 `--san` 时只写 CN，没有 SAN 扩展。给现代 TLS 客户端使用时应显式提供 `--san`。
- 每次签发都生成新的 P-256 密钥对（中间 CA 只负责签名）。
- 终端证书有效期 365 天，且不会超过中间 CA 的到期时间。
- 序列号是 `ring::SystemRandom` 生成的 128-bit 随机正整数；拒绝自增、时间戳等可预测来源，并在签发前对全部已知序列号查重。
- 证书/私钥文件权限分别为 `0644`/`0600`。

### 签名 CSR

申请方自己生成密钥对并提交 PEM CSR，CA 只负责签发终端证书，私钥不进入这台设备：

```bash
# 先把 CAOSPUBLIC 挂载到 /mnt/ca-public（见上节），再以 caos 用户执行
caos-ca sign --csr /mnt/ca-public/requester.csr --out /mnt/ca-public/requester.crt
```

输出示例：

```text
Certificate signed from a certificate signing request.
  serial:       5b0c1f7a4d2e9c3068ab77c1d4e05f92
  common name:  requester.example
  san:          requester.example, 192.0.2.20
  expires:      2027-10-31T06:19:12.516335279Z
  certificate:  /mnt/ca-public/requester.crt
  stored copy:  /mnt/ca-data/db/issued/5b0c1f7a4d2e9c3068ab77c1d4e05f92.crt

The private key stays with the requester; this CA holds no copy of it.
```

- `--csr` 与 `--out` 都由操作员手动指定；`--out` 必须不存在（`O_EXCL`），证书权限 `0644`。
- CSR 必须是 `CERTIFICATE REQUEST` PEM 块且自签名有效，否则拒绝签发。
- 只签终端证书：证书的 KU/EKU、有效期、序列号生成与 `issue` 完全一致（`digitalSignature`、`serverAuth`/`clientAuth`、365 天且不超过中间 CA 到期时间、128-bit 随机序列号），`is_ca` 为 `ExplicitNoCa`。
- CSR 中的 CN 必填且只能有一个；SAN 只接受 DNS 名称与 IP 地址。
- CSR 请求的扩展只接受三种：`subjectAltName`、不含 `keyCertSign`/`cRLSign` 的 `keyUsage`、`CA:FALSE` 的 `basicConstraints`。请求成为 CA、请求签发/吊销权限，或携带其他扩展的 CSR 一律拒绝。
- 签发记录写入 `metadata.json`，`key_source` 为 `csr`，`issued/` 下只有 `.crt` 没有 `.key`；审计链追加一条 `sign-csr` 记录。
- 失败时不会留下只存在于数据库之外的证书：`--out` 已写入而后续步骤失败时会被删除。

### 导出

```bash
# 先把 CAOSPUBLIC 挂载到 /mnt/ca-public（见上节），再以 caos 用户执行
caos-ca export 1d7f6fffa85b6370d3f51c16f95fbed2 \
    /mnt/ca-public/1d7f6fffa85b6370d3f51c16f95fbed2.crt \
    --key /mnt/ca-public/1d7f6fffa85b6370d3f51c16f95fbed2.key
```

输出示例：

```text
Certificate exported.
  serial:       1d7f6fffa85b6370d3f51c16f95fbed2
  status:       active
  expires:      2027-10-31T06:19:12.516335279Z
  key source:   ca
  certificate:  /mnt/ca-public/1d7f6fffa85b6370d3f51c16f95fbed2.crt
  private key:  /mnt/ca-public/1d7f6fffa85b6370d3f51c16f95fbed2.key

The exported private key is no longer protected by the CA database;
treat the destination as secret material and remove it once deployed.
Use `caos-ca verify` and the revocation list to assess current validity.
```

- `<序列号>` 使用与 `revoke` 相同的规范化和校验规则：可带 `0x` 前缀或冒号，内部转为 32 位小写十六进制；只接受 `metadata.json` 中已登记的签发证书。
- 证书写入 `<PATH>`（`0644`）。给出 `--key <PATH>` 时同时把 `issued/<serial>.key` 写入该路径（`0600`），并在写入前校验私钥与证书公钥匹配；省略 `--key` 时只导出证书，输出 `private key: not exported`。
- `key_source` 为 `csr` 的证书本机没有私钥：此时带 `--key` 会报错，只导出证书时输出 `private key: none; the key belongs to the requester`。
- 导出前获取排他运行锁，并执行 `require_initialized` 与 `check_integrity`；同时校验证书文件与元数据记录的 SHA-256 一致。
- 两个目标文件都必须不存在。已存在时命令失败且不覆盖；任一步骤失败都会删除本次已写入的文件，不留半截密钥。
- 导出私钥会向审计链追加一条 `export-key` 记录；只导出证书不写审计日志，也不改变 CA 数据。
- `status` 为 `active` / `expired` / `revoked`。过期或已吊销证书仍可导出（文件保留用于审计），但命令会打印警告；**成功导出不代表证书当前有效**。
- 导出到 FAT32 时文件权限位不被保留，私钥的保密性靠挂载选项（`uid/gid=1000`、`umask=0077`）与介质管控实现。

### 列表

```bash
caos-ca list
```

```text
SERIAL                           COMMON NAME                              EXPIRES (UTC)              STATUS
1d7f6fffa85b6370d3f51c16f95fbed2 server.example                           2027-10-31T06:19:12.516335279Z active
308959eaff31ecf7493ca152e2eef708 client.example                           2027-10-31T06:19:12.517215087Z expired
```

状态取值：`active`（未吊销且未到期）、`expired`（未吊销但已到期）、`revoked`（在 `revoked.json` 中）。

### 吊销

```bash
caos-ca revoke --serial 1d7f6fffa85b6370d3f51c16f95fbed2
```

输出：

```text
Certificate revoked.
  serial:      1d7f6fffa85b6370d3f51c16f95fbed2
  revoked at:  2026-10-31T06:19:15.571897253Z
```

- 序列号可带 `0x` 前缀或冒号，内部规范化为 32 位小写十六进制。
- 证书和私钥文件会保留以便审计；`revoked.json` 更新后 `list` 显示 `revoked`，再次吊销会报错。
- 本实现没有生成 X.509 CRL/PKCS#7，而是维护 JSON 吊销列表（范围限制见 [design.md](design.md#已知限制)）。

### 校验

```bash
caos-ca verify
```

输出示例：

```text
Verification successful.
  system time:          2026-10-31T06:19:15.572862813Z
  root CA:              CN=CAOS Test CA Root CA, O=CAOS, OU=Air-Gapped Certificate Authority
  intermediate CA:      CN=CAOS Test CA Issuing CA, O=CAOS, OU=Air-Gapped Certificate Authority
  issued certificates:  2
  revoked certificates: 1
  audit entries:        4
  audit chain:          intact (audit file /mnt/ca-data/audit/audit.jsonl)
```

`verify` 实际检查：

- 系统时钟不早于二进制编译期时间，且不处于不合理的远期；
- `integrity.json` 中根/中间证书、根密钥密文、中间私钥、元数据、吊销列表的 SHA-256 和大小；
- 根证书自签名；中间证书由根证书签名；根/中间均为 CA；证书时间有效；
- 中间私钥与中间证书公钥匹配；
- 每个已签发证书的 SHA-256、序列号、由中间 CA 签名、未过期、权限受限；`key_source` 为 `csr` 的证书跳过本地私钥匹配（私钥在申请方手里），其余校验照常；
- 吊销列表只引用已签发序列号且无重复；
- 私有文件权限无 group/other 访问；
- 审计 JSONL 的 SHA-256 链、`time_source=system_clock`、时间戳有序且不在未来。

任何一步失败都会输出非零退出码，并在 `caos-ca: error:` 后给出具体原因。校验项的完整语义与安全边界见 [security-model.md](security-model.md)。

## 配置文件

`/etc/caos-ca/config.toml`（镜像中 `0444`）：

```toml
ca_name = "CAOS"
data_dir = "/mnt/ca-data"
runtime_dir = "/run/caos-ca"
```

`runtime_dir` 可省略，默认即 `/run/caos-ca`。配置由 `caos-ca --config <path>` 覆盖（开发/测试用），生产默认路径固定为 `/etc/caos-ca/config.toml`。
