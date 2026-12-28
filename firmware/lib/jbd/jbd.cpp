#include "jbd.h"

#include <cstring>

namespace jbd {

namespace {
constexpr size_t HEAD = 4;  // DD, register, status, length
constexpr size_t TAIL = 3;  // checksum, 77
constexpr size_t MIN_BASIC = 23;

uint16_t u16(const uint8_t* p) { return static_cast<uint16_t>(p[0] << 8 | p[1]); }

// A whole undamaged answer about this register, without errors.
bool sound(const uint8_t* f, size_t len, uint8_t reg) {
  if (len < HEAD + TAIL || len != HEAD + f[3] + TAIL) return false;
  if (f[0] != 0xDD || f[1] != reg || f[2] != 0x00 || f[len - 1] != 0x77) return false;
  uint16_t sum = 0;
  for (size_t i = 2; i < len - TAIL; i++) sum += f[i];
  return static_cast<uint16_t>(sum + u16(f + len - TAIL)) == 0;
}
}  // namespace

Result Assembler::push(const uint8_t* data, size_t len) {
  if (len_ == 0 && (len == 0 || data[0] != 0xDD)) return Result::Incomplete;
  if (len > sizeof(buf_) - len_) return Result::Bad;
  memcpy(buf_ + len_, data, len);
  len_ += len;
  if (len_ < HEAD) return Result::Incomplete;
  const size_t whole = HEAD + buf_[3] + TAIL;
  if (len_ < whole) return Result::Incomplete;
  return len_ == whole ? Result::Ok : Result::Bad;
}

bool parse_basic(const uint8_t* f, size_t len, Basic& out) {
  if (!sound(f, len, 0x03)) return false;
  const size_t n = f[3];
  if (n < MIN_BASIC) return false;

  const uint8_t* d = f + HEAD;
  const size_t temps = d[22];
  if (n < MIN_BASIC + 2 * temps) return false;
  out = {};
  out.volts = u16(d) / 100.0f;
  out.amps = static_cast<int16_t>(u16(d + 2)) / 100.0f;
  out.left_ah = u16(d + 4) / 100.0f;
  out.full_ah = u16(d + 6) / 100.0f;
  out.cycles = u16(d + 8);
  // Cells 1 to 16 come first, then 17 to 32.
  out.balancing = static_cast<uint32_t>(u16(d + 14)) << 16 | u16(d + 12);
  out.protection = u16(d + 16);
  out.pct = d[19];
  out.charge_on = d[20] & 1;
  out.discharge_on = d[20] & 2;
  out.cells = d[21];
  out.temps = temps < MAX_TEMPS ? temps : MAX_TEMPS;
  for (size_t i = 0; i < out.temps; i++) {
    out.temp_c[i] = (static_cast<int>(u16(d + MIN_BASIC + 2 * i)) - 2731) / 10.0f;
  }
  return out.pct <= 100;
}

bool parse_cells(const uint8_t* f, size_t len, Cells& out) {
  if (!sound(f, len, 0x04)) return false;
  const size_t n = f[3] / 2;
  if (n == 0 || n > MAX_CELLS || f[3] % 2) return false;
  out = {};
  out.count = n;
  for (size_t i = 0; i < n; i++) out.mv[i] = u16(f + HEAD + 2 * i);
  return true;
}

}  // namespace jbd
