// Frames of JBD (Xiaoxiang) battery management systems.
#pragma once

#include <cstddef>
#include <cstdint>

namespace jbd {

// The only request there is: read the basic information. Writes to the BMS
// begin with DD 5A and are left out on purpose.
constexpr uint8_t READ_BASIC[] = {0xDD, 0xA5, 0x03, 0x00, 0xFF, 0xFD, 0x77};

constexpr size_t MAX_TEMPS = 8;

struct Basic {
  float volts;
  float amps;  // positive while charging
  float left_ah;
  float full_ah;
  uint16_t cycles;
  uint16_t protection;  // bits; 0 when nothing has tripped
  uint8_t pct;
  bool charge_on;
  bool discharge_on;
  uint8_t cells;
  uint8_t temps;
  float temp_c[MAX_TEMPS];
};

enum class Result { Incomplete, Ok, Bad };

// Puts an answer together from the pieces it arrives in.
class Assembler {
 public:
  void reset() { len_ = 0; }
  Result push(const uint8_t* data, size_t len);
  const uint8_t* data() const { return buf_; }
  size_t size() const { return len_; }

 private:
  uint8_t buf_[4 + 255 + 3];
  size_t len_ = 0;
};

// Checks a whole frame and reads it.
bool parse_basic(const uint8_t* frame, size_t len, Basic& out);

}  // namespace jbd
