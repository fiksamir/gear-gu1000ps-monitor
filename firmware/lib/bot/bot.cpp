#include "bot.h"

#include <cctype>
#include <cmath>
#include <cstdio>

namespace bot {

namespace {
// The same as in gear-ups: less current than this is none.
constexpr float IDLE_A = 0.2f;
constexpr int LEVELS[] = {15, 30};  // the gravest first
constexpr int REARM_PCT = 5;
constexpr int64_t CLOCK_SET = 1'700'000'000;

const char PC_AWAY[] = "ПК не на зв'язку, відповідає плата біля акумулятора.";

std::string number(const char* format, double value) {
  char b[32];
  snprintf(b, sizeof(b), format, value);
  return b;
}

// How long it lasts at the present current; empty when that says nothing.
std::string lasts(const Reading& r) {
  if (!r.discharging() || r.left_ah <= 0) return "";
  const double hours = r.left_ah / -r.amps;
  if (hours > 99) return "";
  const uint32_t secs = static_cast<uint32_t>(hours * 60) * 60;
  return "За нинішнього струму вистачить приблизно на " + duration_text(secs) + ".\n";
}
}  // namespace

bool Reading::discharging() const { return amps <= -IDLE_A; }

std::string duration_text(uint32_t secs) {
  if (secs < 60) return std::to_string(secs) + " с";
  const uint32_t minutes = secs / 60;
  if (minutes < 60) return std::to_string(minutes) + " хв";
  std::string out = std::to_string(minutes / 60) + " год";
  if (minutes % 60) out += " " + std::to_string(minutes % 60) + " хв";
  return out;
}

std::string inverter_text(const Reading& r) {
  if (!r.have) {
    return std::string("Заряд інвертора невідомий: плата ще не прочитала BMS.\n") + PC_AWAY;
  }
  const std::string pct = std::to_string(r.pct) + " %";
  if (!r.fresh()) {
    return "Плата не чує BMS. Останні дані " + duration_text(r.age_s) + " тому: " + pct + ".\n" +
           PC_AWAY;
  }
  const char* doing = r.discharging() ? ", розряджається" : r.amps >= IDLE_A ? ", заряджається" : "";
  return "🔋 Акумулятор інвертора " + pct + doing + ".\n" + lasts(r) + "Напруга " +
         number("%.2f", r.volts) + " В, струм " + number("%.1f", std::fabs(r.amps)) +
         " А (лише акумулятор із BMS).\nДані " + duration_text(r.age_s) + " тому. " + PC_AWAY;
}

std::string answer(const std::string& message, const Reading& r) {
  // "/inverter@my_bot" too.
  std::string command;
  for (char c : message) {
    if (c == '@' || isspace(static_cast<unsigned char>(c))) break;
    command += static_cast<char>(tolower(static_cast<unsigned char>(c)));
  }
  if (command == "/inverter") return inverter_text(r);
  return "ПК вимкнено, спить або не має мережі, тож команда не виконана. "
         "Зараз працює лише /inverter.";
}

bool worth_answering(int64_t date, int64_t now) {
  return now < CLOCK_SET || now - date <= static_cast<int64_t>(MESSAGE_MAX_AGE_S);
}

int Alerts::due(const Reading& r) {
  if (!r.fresh()) return 0;
  while (told_ != NONE && r.pct >= told_ + REARM_PCT) {
    int above = NONE;
    for (int level : LEVELS) {
      if (level > told_ && level < above) above = level;
    }
    told_ = above;
  }
  if (!r.discharging()) return 0;
  for (int level : LEVELS) {
    if (r.pct <= level) return level < told_ ? level : 0;
  }
  return 0;
}

std::string alert_text(const Reading& r) {
  return "⚠️ Акумулятор інвертора розряджається: " + std::to_string(r.pct) + " %.\n" + lasts(r) +
         PC_AWAY;
}

}  // namespace bot
