// Reads the BMS of the inverter's battery over Bluetooth and serves what it
// says over Wi-Fi: / for gear-ups, /debug to see why there is nothing. While
// the PC is off it also answers in Telegram in its stead.

#include <Arduino.h>
#include <ArduinoJson.h>
#include <ESPmDNS.h>
#include <HTTPClient.h>
#include <NetworkClientSecure.h>
#include <NimBLEDevice.h>
#include <Preferences.h>
#include <Update.h>
#include <WebServer.h>
#include <WiFi.h>
#include <bot.h>
#include <esp_heap_caps.h>
#include <esp_ota_ops.h>
#include <esp_system.h>
#include <esp_timer.h>
#include <jbd.h>

#include "secrets.h"
#include "telegram_roots.h"

namespace {

constexpr char HOSTNAME[] = "gear-bms";
constexpr char UPDATE_USER[] = "gear";
// Between readings the BMS is left alone, so that a phone can connect to it.
constexpr uint32_t PERIOD_MS = 45'000;
constexpr uint32_t SCAN_MS = 8'000;
constexpr uint32_t CONNECT_MS = 10'000;
constexpr uint32_t REPLY_MS = 2'000;
constexpr int ASK_TIMES = 4;
// After this many failures in a row the BMS is looked for anew.
constexpr uint32_t RESCAN_AFTER = 3;
constexpr uint32_t WIFI_RETRY_S = 30;
// Nobody is near to press the reset button.
constexpr uint32_t WIFI_LOST_RESTART_S = 15 * 60;
constexpr uint32_t BLE_STUCK_RESTART_S = 5 * 60;
// Telegram holds the answer for so long when there is nothing new.
constexpr uint32_t POLL_S = 20;
constexpr uint32_t TELEGRAM_RETRY_MS = 10'000;
constexpr uint32_t TASK_STACK = 14'336;

const NimBLEUUID SERVICE("ff00");
const NimBLEUUID NOTIFY("ff01");
const NimBLEUUID WRITE("ff02");

struct State {
  bool have = false;
  jbd::Basic basic{};
  jbd::Cells cells{};
  uint32_t read_at = 0;
  String stage = "starting";
  String error;
  String device;
  int rssi = 0;
  uint32_t reads = 0;
  uint32_t failures = 0;
  String seen;   // JSON array of the last scan
  String frame;  // the last answer, in hex
  String telegram = "not used yet";
  uint32_t largest_block = 0;  // free memory in one piece during a request
};

State state;
SemaphoreHandle_t state_lock;
SemaphoreHandle_t reply_ready;
jbd::Assembler reply;
volatile bool reply_ok = false;
volatile bool updating = false;
volatile uint32_t ble_alive = 0;
// When the PC last asked; from the start it gets the time to do so.
volatile uint32_t pc_seen = 0;
volatile bool try_telegram = false;

TaskHandle_t task = nullptr;
WebServer server(80);

uint32_t now_s() { return static_cast<uint32_t>(esp_timer_get_time() / 1'000'000); }

template <typename F>
void with_state(F f) {
  xSemaphoreTake(state_lock, portMAX_DELAY);
  f(state);
  xSemaphoreGive(state_lock);
}

void stage(const char* s) {
  ble_alive = now_s();
  Serial.printf("[ble] %s\n", s);
  with_state([&](State& st) { st.stage = s; });
}

String quoted(const char* s) {
  String out = "\"";
  for (; *s; s++) {
    const uint8_t c = *s;
    if (c == '"' || c == '\\') {
      out += '\\';
      out += *s;
    } else if (c < 0x20 || c > 0x7E) {
      out += '?';
    } else {
      out += *s;
    }
  }
  return out + '"';
}

String hex(const uint8_t* data, size_t len) {
  String out;
  char b[3];
  for (size_t i = 0; i < len; i++) {
    snprintf(b, sizeof(b), "%02X", data[i]);
    out += b;
  }
  return out;
}

// ---- Bluetooth ----

// How surely this is the BMS; 0 when it is not.
int match(const NimBLEAdvertisedDevice* d) {
  if (BMS_ADDRESS[0] && strcasecmp(d->getAddress().toString().c_str(), BMS_ADDRESS) == 0) return 3;
  if (BMS_NAME[0] && d->getName() == BMS_NAME) return 2;
  return d->isAdvertisingService(SERVICE) ? 1 : 0;
}

bool find_bms(NimBLEAddress& found) {
  stage("scanning");
  NimBLEScan* scan = NimBLEDevice::getScan();
  scan->setActiveScan(true);
  // Leaves the shared radio some time for Wi-Fi.
  scan->setInterval(100);
  scan->setWindow(50);
  NimBLEScanResults results = scan->getResults(SCAN_MS, false);

  String seen = "[";
  const NimBLEAdvertisedDevice* best = nullptr;
  int best_match = 0;
  for (const NimBLEAdvertisedDevice* d : results) {
    if (seen.length() > 1) seen += ",";
    seen += "{\"address\":" + quoted(d->getAddress().toString().c_str()) +
            ",\"name\":" + quoted(d->getName().c_str()) + ",\"rssi\":" + String(d->getRSSI()) +
            ",\"jbd\":" + (d->isAdvertisingService(SERVICE) ? "true" : "false") + "}";
    const int m = match(d);
    if (m > best_match || (m && m == best_match && d->getRSSI() > best->getRSSI())) {
      best = d;
      best_match = m;
    }
  }
  seen += "]";
  Serial.printf("[ble] %d devices nearby\n", results.getCount());
  with_state([&](State& st) {
    st.seen = seen;
    if (best) {
      st.device = String(best->getAddress().toString().c_str()) + " " + best->getName().c_str();
      st.rssi = best->getRSSI();
    }
  });
  if (best) found = best->getAddress();
  scan->clearResults();
  return best != nullptr;
}

void on_notify(NimBLERemoteCharacteristic*, uint8_t* data, size_t len, bool) {
  const jbd::Result r = reply.push(data, len);
  if (r == jbd::Result::Incomplete) return;
  reply_ok = r == jbd::Result::Ok;
  xSemaphoreGive(reply_ready);
}

// Sends a request until `parse` accepts the answer. Null when it went well,
// otherwise what failed.
template <typename T>
const char* request(NimBLEClient* client, NimBLERemoteCharacteristic* out,
                    const uint8_t (&frame)[7], bool (*parse)(const uint8_t*, size_t, T&),
                    T& into) {
  const char* error = "no answer";
  // A sleeping BMS often misses the first request.
  for (int i = 0; i < ASK_TIMES && client->isConnected(); i++) {
    // Stops a late piece of the previous answer from mixing in.
    delay(200);
    reply.reset();
    xSemaphoreTake(reply_ready, 0);
    if (!out->writeValue(frame, sizeof(frame), !out->canWriteNoResponse())) {
      error = "cannot send the request";
      continue;
    }
    if (xSemaphoreTake(reply_ready, pdMS_TO_TICKS(REPLY_MS)) != pdTRUE) continue;
    const String raw = hex(reply.data(), reply.size());
    with_state([&](State& st) { st.frame = raw; });
    if (reply_ok && parse(reply.data(), reply.size(), into)) return nullptr;
    error = "damaged answer";
  }
  return error;
}

const char* ask(NimBLEClient* client) {
  NimBLERemoteService* service = client->getService(SERVICE);
  if (!service) return "no service FF00";
  NimBLERemoteCharacteristic* in = service->getCharacteristic(NOTIFY);
  NimBLERemoteCharacteristic* out = service->getCharacteristic(WRITE);
  if (!in || !out) return "no characteristic FF01 or FF02";
  if (!in->subscribe(true, on_notify)) return "cannot subscribe";
  const int rssi = client->getRssi();

  stage("asking");
  jbd::Basic basic;
  if (const char* error = request(client, out, jbd::READ_BASIC, jbd::parse_basic, basic)) {
    return error;
  }
  Serial.printf("[ble] %u%% %.2f V %.2f A\n", basic.pct, basic.volts, basic.amps);
  // The rest is worth having without the cells too.
  jbd::Cells cells{};
  const char* error = request(client, out, jbd::READ_CELLS, jbd::parse_cells, cells);
  with_state([&](State& st) {
    st.have = true;
    st.basic = basic;
    st.cells = error ? jbd::Cells{} : cells;
    st.read_at = now_s();
    st.rssi = rssi;
    st.reads++;
  });
  return error;
}

// ---- Telegram ----

// Only one program at a time may ask Telegram for messages, so the board does
// it only when the PC has been silent for long.
bool on_duty() {
  return BOT_TOKEN[0] && !updating && WiFi.status() == WL_CONNECTED &&
         now_s() - pc_seen > bot::PC_SILENT_S;
}

// The HTTP status, or a negative number without an answer.
int telegram(const char* token, const char* method, const JsonDocument& body,
             JsonDocument& reply, uint32_t wait_s = 0) {
  ble_alive = now_s();
  static const JsonDocument filter = [] {
    JsonDocument f;
    f["ok"] = true;
    f["error_code"] = true;
    JsonObject update = f["result"][0].to<JsonObject>();
    update["update_id"] = true;
    update["message"]["date"] = true;
    update["message"]["text"] = true;
    update["message"]["chat"]["id"] = true;
    update["callback_query"]["id"] = true;
    update["callback_query"]["message"]["chat"]["id"] = true;
    return f;
  }();
  NetworkClientSecure tls;
  tls.setCACert(TELEGRAM_ROOTS);
  tls.setHandshakeTimeout(20);
  HTTPClient http;
  http.useHTTP10(true);  // no chunks in the stream
  http.setReuse(false);
  http.setConnectTimeout(10'000);
  http.setTimeout((wait_s + 10) * 1000);
  // Neither this address nor errors with it may get to /debug: the token is there.
  if (!http.begin(tls, String("https://api.telegram.org/bot") + token + "/" + method)) return -1;
  http.addHeader("Content-Type", "application/json");
  String text;
  serializeJson(body, text);
  const int status = http.POST(text);
  const uint32_t block = heap_caps_get_largest_free_block(MALLOC_CAP_8BIT);
  const bool read = status > 0 && !deserializeJson(reply, http.getStream(),
                                                   DeserializationOption::Filter(filter));
  http.end();
  ble_alive = now_s();
  const String said = status < 0 ? HTTPClient::errorToString(status) : String(status);
  Serial.printf("[telegram] %s: %s\n", method, said.c_str());
  with_state([&](State& st) {
    st.telegram = String(method) + ": " + said;
    st.largest_block = block;
  });
  return status > 0 && !read ? -2 : status;
}

bool say(const std::string& text) {
  JsonDocument body, reply;
  body["chat_id"] = BOT_CHAT_ID;
  body["text"] = text;
  return telegram(BOT_TOKEN, "sendMessage", body, reply) == 200;
}

bot::Reading reading() {
  bot::Reading r;
  with_state([&](State& st) {
    r.have = st.have;
    r.age_s = now_s() - st.read_at;
    r.pct = st.basic.pct;
    r.volts = st.basic.volts;
    r.amps = st.basic.amps;
    r.left_ah = st.basic.left_ah;
  });
  return r;
}

// Outlives a restart: the power blinks when the inverter takes over.
int told_level() {
  Preferences p;
  if (!p.begin("bot", true)) return bot::Alerts::NONE;
  const int level = p.getInt("told", bot::Alerts::NONE);
  p.end();
  return level;
}

void remember_level(int level) {
  Preferences p;
  if (!p.begin("bot", false)) return;
  p.putInt("told", level);
  p.end();
}

void warn_if_low() {
  static bot::Alerts alerts(told_level());
  const int before = alerts.told();
  const bot::Reading r = reading();
  const int level = alerts.due(r);
  if (level && say(bot::alert_text(r))) alerts.sent(level);
  if (alerts.told() != before) remember_level(alerts.told());
}

// Waits for messages and answers them. False when that failed.
bool answer_messages(uint32_t wait_s) {
  static int64_t offset = 0;
  JsonDocument body, reply;
  body["offset"] = offset;
  body["timeout"] = wait_s;
  body["limit"] = 5;
  // Telegram remembers this list: the same as gear-ups asks for.
  body["allowed_updates"].add("message");
  body["allowed_updates"].add("callback_query");
  const int status = telegram(BOT_TOKEN, "getUpdates", body, reply, wait_s);
  if (status == 409) pc_seen = now_s();  // the PC is asking too
  if (status != 200) return false;

  for (JsonObject u : reply["result"].as<JsonArray>()) {
    offset = max<int64_t>(offset, u["update_id"].as<int64_t>() + 1);
    JsonObject message = u["message"];
    JsonObject button = u["callback_query"];
    if (message && message["chat"]["id"].as<int64_t>() == BOT_CHAT_ID &&
        bot::worth_answering(message["date"].as<int64_t>(), time(nullptr))) {
      say(bot::answer(message["text"] | "", reading()));
    } else if (button && button["message"]["chat"]["id"].as<int64_t>() == BOT_CHAT_ID) {
      JsonDocument note, ignored;
      note["callback_query_id"] = button["id"];
      note["text"] = "ПК не на зв'язку: кнопка зараз не діє.";
      telegram(BOT_TOKEN, "answerCallbackQuery", note, ignored);
    }
  }
  return true;
}

// Between readings, never along with them: one radio and little memory.
void pause_with_telegram() {
  const uint32_t from = millis();
  for (;;) {
    ble_alive = now_s();
    const uint32_t passed = millis() - from;
    if (passed >= PERIOD_MS) return;
    const uint32_t left_s = (PERIOD_MS - passed) / 1000;
    if (try_telegram) {
      // Shows whether Telegram can be reached at all, with a token of no bot.
      try_telegram = false;
      JsonDocument none, ignored;
      none.to<JsonObject>();
      telegram("1:none", "getMe", none, ignored);
    } else if (left_s >= 5 && on_duty()) {
      warn_if_low();
      if (!answer_messages(min(left_s, POLL_S))) delay(TELEGRAM_RETRY_MS);
    } else {
      delay(500);
    }
  }
}

void ble_task(void*) {
  NimBLEClient* client = NimBLEDevice::createClient();
  client->setConnectTimeout(CONNECT_MS);
  NimBLEAddress address;
  bool known = false;
  uint32_t failed = 0;
  for (;;) {
    ble_alive = now_s();
    if (updating) {
      delay(500);
      continue;
    }
    const char* error = nullptr;
    if (!known) known = find_bms(address);
    if (!known) {
      error = "BMS not found";
    } else {
      stage("connecting");
      error = client->connect(address) ? ask(client) : "cannot connect";
      if (client->isConnected()) client->disconnect();
      // The BMS advertises again only once the link is really closed.
      for (int i = 0; i < 20 && client->isConnected(); i++) delay(100);
    }
    failed = error ? failed + 1 : 0;
    if (failed >= RESCAN_AFTER) {
      known = false;
      failed = 0;
    }
    if (error) Serial.printf("[ble] %s\n", error);
    with_state([&](State& st) {
      st.error = error ? error : "";
      if (error) st.failures++;
    });
    stage("waiting");
    pause_with_telegram();
  }
}

// ---- Wi-Fi ----

void send_json(const String& body) {
  server.sendHeader("Cache-Control", "no-store");
  server.send(200, "application/json", body);
}

// Everything here is about the one battery the BMS sits in.
void serve_battery() {
  // gear-ups adds this when it runs the bot itself.
  if (server.hasArg("bot")) pc_seen = now_s();
  State st;
  with_state([&](State& s) { st = s; });
  if (!st.have) {
    send_json("{\"battery\":null,\"age_s\":null}");
    return;
  }
  const jbd::Basic& b = st.basic;
  char buf[384];
  snprintf(buf, sizeof(buf),
           "{\"battery\":{\"pct\":%u,\"volts\":%.2f,\"amps\":%.2f,\"left_ah\":%.2f,"
           "\"full_ah\":%.2f,\"cycles\":%u,\"balancing\":%lu,\"protection\":%u,\"charge_on\":%s,"
           "\"discharge_on\":%s,\"cells\":%u,\"temps_c\":[",
           b.pct, b.volts, b.amps, b.left_ah, b.full_ah, b.cycles,
           static_cast<unsigned long>(b.balancing), b.protection,
           b.charge_on ? "true" : "false", b.discharge_on ? "true" : "false", b.cells);
  String body = buf;
  for (size_t i = 0; i < b.temps; i++) {
    if (i) body += ",";
    body += String(b.temp_c[i], 1);
  }
  body += "],\"cells_mv\":[";
  for (size_t i = 0; i < st.cells.count; i++) {
    if (i) body += ",";
    body += String(st.cells.mv[i]);
  }
  body += "],\"rssi\":" + String(st.rssi);
  body += "},\"age_s\":" + String(now_s() - st.read_at) + "}";
  send_json(body);
}

void serve_debug() {
  if (server.hasArg("telegram")) try_telegram = true;
  State st;
  with_state([&](State& s) { st = s; });
  String body = "{\"built\":" + quoted(__DATE__ " " __TIME__);
  body += ",\"image\":" + quoted(esp_ota_get_running_partition()->label);
  body += ",\"uptime_s\":" + String(now_s());
  body += ",\"reset_reason\":" + String(static_cast<int>(esp_reset_reason()));
  body += ",\"free_heap\":" + String(ESP.getFreeHeap());
  body += ",\"min_free_heap\":" + String(ESP.getMinFreeHeap());
  body += ",\"largest_block\":" + String(heap_caps_get_largest_free_block(MALLOC_CAP_8BIT));
  body += ",\"free_stack\":" + String(uxTaskGetStackHighWaterMark(task));
  body += ",\"bot\":" + quoted(!BOT_TOKEN[0] ? "off" : on_duty() ? "on duty" : "standby");
  body += ",\"pc_silent_s\":" + String(now_s() - pc_seen);
  body += ",\"telegram\":" + quoted(st.telegram.c_str());
  body += ",\"telegram_largest_block\":" + String(st.largest_block);
  body += ",\"wifi_rssi\":" + String(WiFi.RSSI());
  body += ",\"stage\":" + quoted(st.stage.c_str());
  body += ",\"error\":" + (st.error.length() ? quoted(st.error.c_str()) : String("null"));
  body += ",\"bms\":" + quoted(st.device.c_str());
  body += ",\"bms_rssi\":" + String(st.rssi);
  body += ",\"reads\":" + String(st.reads);
  body += ",\"failures\":" + String(st.failures);
  body += ",\"age_s\":" + (st.have ? String(now_s() - st.read_at) : String("null"));
  body += ",\"last_frame\":" + quoted(st.frame.c_str());
  body += ",\"seen\":" + (st.seen.length() ? st.seen : String("[]")) + "}";
  send_json(body);
}

bool may_update() {
  return OTA_PASSWORD[0] && server.authenticate(UPDATE_USER, OTA_PASSWORD);
}

void serve_update_login() {
  if (!may_update()) {
    server.requestAuthentication(DIGEST_AUTH);
    return;
  }
  server.send(200, "text/plain", "ready");
}

// Called for each piece of the new firmware as it comes.
void take_update() {
  static bool allowed = false;
  HTTPUpload& up = server.upload();
  if (up.status == UPLOAD_FILE_START) {
    allowed = may_update();
    if (!allowed) return;
    updating = true;
    Serial.println("[update] receiving");
    if (Update.begin(UPDATE_SIZE_UNKNOWN)) Update.setMD5(server.arg("md5").c_str());
  } else if (!allowed) {
    return;
  } else if (up.status == UPLOAD_FILE_WRITE) {
    if (Update.isRunning()) Update.write(up.buf, up.currentSize);
  } else if (up.status == UPLOAD_FILE_END) {
    if (Update.isRunning()) Update.end(true);
    updating = false;
  } else {
    Update.abort();
    updating = false;
  }
}

void finish_update() {
  if (!may_update()) {
    server.requestAuthentication(DIGEST_AUTH);
    return;
  }
  if (!Update.isFinished() || Update.hasError()) {
    server.send(500, "text/plain", Update.errorString());
    return;
  }
  server.send(200, "text/plain", "ok");
  Serial.println("[update] restarting");
  delay(500);
  ESP.restart();
}

void start_services() {
  // It can be reached, so it can be updated again: keep this firmware.
  esp_ota_mark_app_valid_cancel_rollback();
  Serial.printf("[wifi] http://%s/ or http://%s.local/\n", WiFi.localIP().toString().c_str(),
                HOSTNAME);
  MDNS.begin(HOSTNAME);
  configTime(0, 0, "pool.ntp.org", "time.google.com");
  server.on("/", HTTP_GET, serve_battery);
  server.on("/debug", HTTP_GET, serve_debug);
  server.on("/update", HTTP_GET, serve_update_login);
  server.on("/update", HTTP_POST, finish_update, take_update);
  server.begin();
}

void keep_wifi() {
  static bool started = false;
  static uint32_t last_up = 0;
  static uint32_t next_try = 0;
  const uint32_t now = now_s();
  if (WiFi.status() == WL_CONNECTED) {
    last_up = now;
    if (!started) {
      started = true;
      start_services();
    }
    return;
  }
  if (now - last_up > WIFI_LOST_RESTART_S) ESP.restart();
  if (now >= next_try) {
    next_try = now + WIFI_RETRY_S;
    Serial.println("[wifi] connecting");
    WiFi.disconnect();
    WiFi.begin(WIFI_SSID, WIFI_PASSWORD);
  }
}

}  // namespace

// Firmware that came over Wi-Fi is on trial until it gets on the network; a
// restart before that brings the previous one back.
extern "C" bool verifyRollbackLater() { return true; }

void setup() {
  Serial.begin(115200);
  state_lock = xSemaphoreCreateMutex();
  reply_ready = xSemaphoreCreateBinary();
  if (WIFI_SSID[0]) {
    WiFi.persistent(false);
    WiFi.mode(WIFI_STA);
    WiFi.setHostname(HOSTNAME);
  } else {
    Serial.println("[wifi] off: no network set in secrets.h");
  }
  NimBLEDevice::init("");
  ble_alive = now_s();
  xTaskCreate(ble_task, "ble", TASK_STACK, nullptr, 1, &task);
}

void loop() {
  if (WIFI_SSID[0]) {
    keep_wifi();
    if (WiFi.status() == WL_CONNECTED) server.handleClient();
  }
  // Read before the clock: the other task may move it on in between.
  const uint32_t alive = ble_alive;
  if (!updating && now_s() - alive > BLE_STUCK_RESTART_S) ESP.restart();
  delay(5);
}
