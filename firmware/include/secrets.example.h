// Copy to secrets.h and fill in. secrets.h stays out of git.
#pragma once

// The network must be 2.4 GHz. Write between R"( and )" just as it is.
constexpr char WIFI_SSID[] = R"()";
constexpr char WIFI_PASSWORD[] = R"()";

// Guards firmware updates over Wi-Fi. Letters and digits only.
constexpr char OTA_PASSWORD[] = "";

// The BMS: its Bluetooth address ("a5:c2:37:..") and name, as its phone app
// shows them. With neither, any device that advertises the JBD service will do.
constexpr char BMS_ADDRESS[] = "";
constexpr char BMS_NAME[] = "";

// The Telegram bot of gear-ups, which the board stands in for while the PC is
// off: the same token, and "chat_id" from %ProgramData%\GearUps\telegram.json.
// With an empty token it does not.
constexpr char BOT_TOKEN[] = "";
constexpr long long BOT_CHAT_ID = 0;
