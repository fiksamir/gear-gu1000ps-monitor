// What the board says in Telegram while the PC is off, and when. Plain logic:
// no network and no hardware here.
#pragma once

#include <cstdint>
#include <string>

namespace bot {

// The PC asks the board every minute, and every other after a failure. Silent
// for this long it is off, or asleep.
constexpr uint32_t PC_SILENT_S = 5 * 60;
// Longer than that, so that what was asked meanwhile is still answered.
constexpr uint32_t MESSAGE_MAX_AGE_S = 15 * 60;
// An older reading no longer tells the present charge.
constexpr uint32_t FRESH_S = 5 * 60;

struct Reading {
  bool have = false;
  uint32_t age_s = 0;
  int pct = 0;
  float volts = 0;
  float amps = 0;  // positive while charging
  float left_ah = 0;

  bool fresh() const { return have && age_s <= FRESH_S; }
  bool discharging() const;
};

// "1 год 5 хв", "7 хв", "40 с".
std::string duration_text(uint32_t secs);

// The answer to /inverter.
std::string inverter_text(const Reading& r);

// The answer to any message in the linked chat.
std::string answer(const std::string& message, const Reading& r);

// Whether a message sent at `date` is worth answering at `now` (unix; a clock
// that is not set yet lets everything through).
bool worth_answering(int64_t date, int64_t now);

// Warns once at each of the levels while the battery discharges.
class Alerts {
 public:
  // The level last warned about; NONE when there was none.
  static constexpr int NONE = 101;

  explicit Alerts(int told = NONE) : told_(told) {}
  int told() const { return told_; }
  // The level to warn about now, or 0. Forgets the levels well above which the
  // charge has risen.
  int due(const Reading& r);
  // To be called once the warning is really sent.
  void sent(int level) { told_ = level; }

 private:
  int told_;
};

std::string alert_text(const Reading& r);

}  // namespace bot
