#include <Arduino.h>
#include <jbd.h>
#include <unity.h>

#include <cstring>

using namespace jbd;

// 13.20 V, -16.90 A, 67.00 of 100.00 Ah, 12 cycles, 67 %, 4 cells, 21.5 and -3.1 C.
static uint8_t frame[4 + 27 + 3] = {
    0xDD, 0x03, 0x00, 27,                            //
    0x05, 0x28, 0xF9, 0x66, 0x1A, 0x2C, 0x27, 0x10,  //
    0x00, 0x0C, 0x2F, 0x5A, 0x00, 0x00, 0x00, 0x00,  //
    0x00, 0x00, 0x21, 67,   0x03, 0x04, 0x02,        //
    0x0B, 0x82, 0x0A, 0x8C,                          //
    0x00, 0x00, 0x77};

static void seal() {
  uint16_t sum = 0;
  for (size_t i = 2; i < sizeof(frame) - 3; i++) sum += frame[i];
  sum = -sum;
  frame[sizeof(frame) - 3] = sum >> 8;
  frame[sizeof(frame) - 2] = sum & 0xFF;
}

void setUp() { seal(); }
void tearDown() {}

static void reads_a_frame() {
  Basic b;
  TEST_ASSERT_TRUE(parse_basic(frame, sizeof(frame), b));
  TEST_ASSERT_FLOAT_WITHIN(0.001, 13.20, b.volts);
  TEST_ASSERT_FLOAT_WITHIN(0.001, -16.90, b.amps);
  TEST_ASSERT_FLOAT_WITHIN(0.001, 67.0, b.left_ah);
  TEST_ASSERT_FLOAT_WITHIN(0.001, 100.0, b.full_ah);
  TEST_ASSERT_EQUAL(12, b.cycles);
  TEST_ASSERT_EQUAL(67, b.pct);
  TEST_ASSERT_TRUE(b.charge_on && b.discharge_on);
  TEST_ASSERT_EQUAL(4, b.cells);
  TEST_ASSERT_EQUAL(2, b.temps);
  TEST_ASSERT_FLOAT_WITHIN(0.01, 21.5, b.temp_c[0]);
  TEST_ASSERT_FLOAT_WITHIN(0.01, -3.1, b.temp_c[1]);
}

// As the battery's BMS sent it; its phone app showed the same at that moment.
static void reads_a_real_frame() {
  const uint8_t real[] = {0xDD, 0x03, 0x00, 0x22, 0x05, 0x4A, 0x00, 0x00, 0x26, 0x17, 0x27,
                          0x10, 0x00, 0xB1, 0x30, 0xDC, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                          0x66, 0x63, 0x03, 0x04, 0x01, 0x0B, 0x6B, 0x00, 0x00, 0x00, 0x26,
                          0x48, 0x26, 0x17, 0x00, 0x00, 0xFB, 0x6C, 0x77};
  Basic b;
  TEST_ASSERT_TRUE(parse_basic(real, sizeof(real), b));
  TEST_ASSERT_EQUAL(99, b.pct);
  TEST_ASSERT_FLOAT_WITHIN(0.001, 13.54, b.volts);
  TEST_ASSERT_FLOAT_WITHIN(0.001, 0.0, b.amps);
  TEST_ASSERT_FLOAT_WITHIN(0.001, 97.51, b.left_ah);
  TEST_ASSERT_EQUAL(177, b.cycles);
  TEST_ASSERT_EQUAL(1, b.temps);
  TEST_ASSERT_FLOAT_WITHIN(0.01, 19.2, b.temp_c[0]);
}

static void joins_pieces() {
  Assembler a;
  const uint8_t stray[] = {0x01, 0x02};
  TEST_ASSERT_TRUE(a.push(stray, 2) == Result::Incomplete);
  TEST_ASSERT_TRUE(a.push(frame, 3) == Result::Incomplete);
  TEST_ASSERT_TRUE(a.push(frame + 3, 17) == Result::Incomplete);
  TEST_ASSERT_TRUE(a.push(frame + 20, sizeof(frame) - 20) == Result::Ok);
  TEST_ASSERT_EQUAL(sizeof(frame), a.size());
  TEST_ASSERT_EQUAL_MEMORY(frame, a.data(), sizeof(frame));
}

static void refuses_damage() {
  Basic b;
  frame[5] ^= 1;
  TEST_ASSERT_FALSE(parse_basic(frame, sizeof(frame), b));
  frame[5] ^= 1;
  TEST_ASSERT_FALSE(parse_basic(frame, sizeof(frame) - 1, b));
  frame[2] = 0x80;  // the BMS reports an error
  seal();
  TEST_ASSERT_FALSE(parse_basic(frame, sizeof(frame), b));
  frame[2] = 0;
  frame[26] = 9;  // more sensors than there is data for
  seal();
  TEST_ASSERT_FALSE(parse_basic(frame, sizeof(frame), b));
  frame[26] = 2;
}

static void refuses_too_much() {
  Assembler a;
  uint8_t big[200] = {0xDD, 0x03, 0x00, 255};
  TEST_ASSERT_TRUE(a.push(big, sizeof(big)) == Result::Incomplete);
  TEST_ASSERT_TRUE(a.push(big, sizeof(big)) == Result::Bad);
}

static void reads_cells() {
  // 3389, 3386, 3388 and 3387 mV.
  uint8_t f[] = {0xDD, 0x04, 0x00, 0x08, 0x0D, 0x3D, 0x0D, 0x3A, 0x0D, 0x3C, 0x0D, 0x3B, 0xFE, 0xD6, 0x77};
  Cells c;
  TEST_ASSERT_TRUE(parse_cells(f, sizeof(f), c));
  TEST_ASSERT_EQUAL(4, c.count);
  TEST_ASSERT_EQUAL(3389, c.mv[0]);
  TEST_ASSERT_EQUAL(3387, c.mv[3]);
  Basic b;
  TEST_ASSERT_FALSE(parse_basic(f, sizeof(f), b));
  f[5]++;
  TEST_ASSERT_FALSE(parse_cells(f, sizeof(f), c));
}

static void requests_only_read() {
  for (const uint8_t* r : {READ_BASIC, READ_CELLS}) {
    TEST_ASSERT_EQUAL_HEX8(0xA5, r[1]);
    TEST_ASSERT_EQUAL_HEX16(0, (uint16_t)(r[2] + r[3] + (r[4] << 8 | r[5])));
  }
}

void setup() {
  delay(2000);
  UNITY_BEGIN();
  RUN_TEST(reads_a_frame);
  RUN_TEST(reads_a_real_frame);
  RUN_TEST(joins_pieces);
  RUN_TEST(refuses_damage);
  RUN_TEST(refuses_too_much);
  RUN_TEST(reads_cells);
  RUN_TEST(requests_only_read);
  UNITY_END();
}

void loop() {}
