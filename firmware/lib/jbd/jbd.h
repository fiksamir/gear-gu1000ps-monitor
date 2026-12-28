// Frames of JBD (Xiaoxiang) battery management systems.
#pragma once

#include <cstddef>
#include <cstdint>

namespace jbd {

// The only requests there are: read the basic information and the voltages of
// the cells. Writes to the BMS begin with DD 5A and are left out on purpose.
constexpr uint8_t READ_BASIC[7] = {0xDD, 0xA5, 0x03, 0x00, 0xFF, 0xFD, 0x77};
constexpr uint8_t READ_CELLS[7] = {0xDD, 0xA5, 0x04, 0x00, 0xFF, 0xFC, 0x77};

constexpr size_t MAX_TEMPS = 8;
constexpr size_t MAX_CELLS = 32;

struct Basic {
  float volts;
  float amps;  // positive while charging
  float left_ah;
  float full_ah;
  uint16_t cycles;
  uint32_t balancing;   // a bit per cell being balanced
  uint16_t protection;  // bits; 0 when nothing has tripped
  uint8_t pct;
  bool charge_on;
  bool discharge_on;
  uint8_t cells;
  uint8_t temps;
  float temp_c[MAX_TEMPS];
};

struct Cells {
  size_t count;
  uint16_t mv[MAX_CELLS];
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
bool parse_cells(const uint8_t* frame, size_t len, Cells& out);

}  // namespace jbd
