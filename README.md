<div align="center">
  <img src="hotcat.svg" width="144" alt="热猫">
  <h1>HotCat · 热猫</h1>
  <p><strong>一只住在 Linux 设备里的语音助手</strong></p>
  <p>说话能打断，聊天有记忆，还能帮你查资料、管设备、跑任务。</p>
  <p><a href="#快速开始">快速开始</a> · <a href="GUIDE.md">使用指南</a> · <a href="ARCHITECTURE.md">架构设计</a> · <a href="STATUS.md">实现状态</a></p>
</div>

热猫用 Rust 编写，可以在没有桌面的 **Linux ARM64** 开发板上独立运行。接上麦克风和扬声器就能语音交互，也可以通过浏览器或 SSH 打字聊天。无需外部智能体或机器人控制板。

## 试着对热猫说

| 你说 | 热猫可以做什么 |
| --- | --- |
| “记住，我更喜欢简短的回答。” | 保存个人偏好，主人语音与文字聊天共享记忆 |
| “帮我查几款露营灯，整理成表格存起来。” | 后台查资料，生成的文件可以在聊天里查看和下载 |
| “每天晚上十点，把音量调到 20%。” | 定时执行设备操作，也能按温度、内存等条件触发任务 |

以上示例使用经典模式，工具和设备权限按需开启。接入表情机器人时，热猫还可以通过串口同步表情和口型。目前已验证模拟串口，实体控制板需要配套固件。

## 快速开始

在 Linux ARM64 上准备稳定版 Rust。以下以 Debian 或 Ubuntu 为例，用普通用户启动服务。

```sh
sudo apt install git build-essential pkg-config libasound2-dev
git clone https://github.com/heiyt/HotCat.git
cd HotCat
cargo build --release --locked
mkdir -p ~/.local/opt/hotcat
cp target/release/hotcat vendor/voice-core/audio/campplus.onnx deploy/hotcat.service ~/.local/opt/hotcat/
cd ~/.local/opt/hotcat
./hotcat serve
```

另开终端运行 `~/.local/opt/hotcat/hotcat url`，在本机浏览器打开完整链接。**链接含管理令牌，请勿分享。** 开发板没有桌面时，使用 [SSH 转发](GUIDE.md#本机访问与-ssh-转发)。

## 选择对话方式

| 方式 | 在设置里填写 |
| --- | --- |
| [文字聊天](GUIDE.md#第一次使用) | 支持 OpenAI 兼容流式对话的接口地址、模型和密钥 |
| [经典语音](GUIDE.md#第一次使用) | 在文字聊天基础上，配置语音识别和语音合成。支持声纹区分主人与访客 |
| [纯豆包](GUIDE.md#纯豆包实时语音) | 配置豆包实时语音，所有说话人按访客处理 |

打开语音页，说 **“你好热猫”** 或点击 **“直接对话”**。关闭网页后设备麦克风仍会待命，可在设置中关闭。

唤醒检测在本机完成。聊天、记忆和任务保存在设备上。唤醒后的音频和对话内容会按配置发给相应服务商，可能产生费用。详见[权限和数据](GUIDE.md#权限和数据)。

---

[Apache-2.0](LICENSE) · 部分语音功能源自 [HotDog](https://github.com/heiyt/HotDog) · [模型来源与许可](vendor/voice-core/audio/SOURCES.txt)
