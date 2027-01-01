// Also builds on a PC: nothing here needs the board.
#include <bot.h>
#include <unity.h>

#include <string>

#ifdef ARDUINO
#include <Arduino.h>
#endif

using namespace bot;

static Reading at(int pct, float amps, uint32_t age = 10) {
  Reading r;
  r.have = true;
  r.age_s = age;
  r.pct = pct;
  r.volts = 13.1f;
  r.amps = amps;
  r.left_ah = static_cast<float>(pct);
  return r;
}

static bool has(const std::string& text, const char* part) {
  return text.find(part) != std::string::npos;
}

void setUp() {}
void tearDown() {}

static void tells_the_charge() {
  const std::string t = inverter_text(at(70, -20));
  TEST_ASSERT_TRUE(has(t, "70 %, розряджається."));
  TEST_ASSERT_TRUE(has(t, "приблизно на 3 год 30 хв."));
  TEST_ASSERT_TRUE(has(t, "13.10 В, струм 20.0 А"));
  TEST_ASSERT_TRUE(has(inverter_text(at(70, 20)), "70 %, заряджається."));
  const std::string idle = inverter_text(at(100, 0));
  TEST_ASSERT_TRUE(has(idle, "100 %.") && !has(idle, "вистачить"));
}

static void tells_what_it_does_not_know() {
  TEST_ASSERT_TRUE(has(inverter_text(Reading{}), "невідомий"));
  const std::string old = inverter_text(at(70, -20, FRESH_S + 60));
  TEST_ASSERT_TRUE(has(old, "6 хв тому: 70 %") && !has(old, "вистачить"));
}

static void answers_commands() {
  const Reading r = at(70, -20);
  TEST_ASSERT_TRUE(answer("/inverter", r) == inverter_text(r));
  TEST_ASSERT_TRUE(answer("/Inverter@gear_bot now", r) == inverter_text(r));
  TEST_ASSERT_TRUE(has(answer("/shutdown", r), "не виконана"));
  TEST_ASSERT_TRUE(has(answer("", r), "/inverter"));
}

static void leaves_old_messages() {
  const int64_t now = 1'798'800'000;
  TEST_ASSERT_TRUE(worth_answering(now - PC_SILENT_S - 60, now));
  TEST_ASSERT_FALSE(worth_answering(now - MESSAGE_MAX_AGE_S - 1, now));
  TEST_ASSERT_TRUE(worth_answering(now, 5));
}

static void warns_once_a_level() {
  Alerts a;
  TEST_ASSERT_EQUAL(0, a.due(at(31, -20)));
  TEST_ASSERT_EQUAL(30, a.due(at(30, -20)));
  TEST_ASSERT_EQUAL(30, a.due(at(29, -20)));  // not sent yet
  a.sent(30);
  TEST_ASSERT_EQUAL(0, a.due(at(29, -20)));
  TEST_ASSERT_EQUAL(0, a.due(at(31, -20)));
  TEST_ASSERT_EQUAL(0, a.due(at(30, -20)));
  TEST_ASSERT_EQUAL(15, a.due(at(15, -20)));
  a.sent(15);
  TEST_ASSERT_EQUAL(0, a.due(at(3, -20)));
  TEST_ASSERT_EQUAL(0, a.due(at(20, 20)));
  TEST_ASSERT_EQUAL(30, a.told());
  TEST_ASSERT_EQUAL(15, a.due(at(14, -20)));
  TEST_ASSERT_EQUAL(0, a.due(at(90, 20)));
  TEST_ASSERT_EQUAL(Alerts::NONE, a.told());
}

static void warns_only_when_it_matters() {
  Alerts a;
  TEST_ASSERT_EQUAL(0, a.due(at(10, 20)));
  TEST_ASSERT_EQUAL(0, a.due(at(10, -20, FRESH_S + 1)));
  TEST_ASSERT_EQUAL(0, a.due(Reading{}));
  TEST_ASSERT_EQUAL(15, a.due(at(10, -20)));  // the gravest only
}

static int run() {
  UNITY_BEGIN();
  RUN_TEST(tells_the_charge);
  RUN_TEST(tells_what_it_does_not_know);
  RUN_TEST(answers_commands);
  RUN_TEST(leaves_old_messages);
  RUN_TEST(warns_once_a_level);
  RUN_TEST(warns_only_when_it_matters);
  return UNITY_END();
}

#ifdef ARDUINO
void setup() {
  delay(2000);
  run();
}
void loop() {}
#else
int main() { return run(); }
#endif
