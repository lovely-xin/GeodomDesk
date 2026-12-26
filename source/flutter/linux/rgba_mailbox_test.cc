// Exercise the exact buffer that the Flutter Linux plugin hands to the engine.
#ifdef NDEBUG
#undef NDEBUG
#endif
#include "rgba_mailbox.h"

#include <array>
#include <atomic>
#include <cassert>
#include <climits>
#include <thread>

using Result = RgbaMailbox::Result;

static void RepeatedPaintAndResize() {
  RgbaMailbox box(true);
  uint32_t w, h;
  const auto blank = box.Read(&w, &h);
  assert(blank[3] == 0 && w == 1 && h == 1);
  uint8_t rgba[] = {7, 6, 5, 4, 0, 0, 0, 0, 3, 2, 1, 0};
  assert(box.Submit(rgba, 12, 1, 2, 8) == Result::kNotify);
  const auto first = box.Read(&w, &h);
  const auto first_stats = box.Snapshot();
  assert(first_stats.first_wait_us == first_stats.peak_wait_us);
  assert(w == 1 && h == 2 && first[4] == 3 && first[7] == 0);
  assert(box.Submit(rgba, 12, 3, 1, 1) == Result::kNotify);
  rgba[0] = 22;
  assert(box.Submit(rgba, 12, 3, 1, 1) == Result::kReplaced);
  rgba[0] = 44;
  assert(first[0] == 7 && first[4] == 3);
  // Bad frames must not destroy a final pending update.
  assert(box.Submit(nullptr, 4, 1, 1, 0) == Result::kRejected);
  assert(box.Submit(rgba, 11, 1, 2, 8) == Result::kRejected);
  assert(box.Submit(rgba, 12, 0, 4, 1) == Result::kRejected);
  assert(box.Submit(rgba, 12, 2, 1, 3) == Result::kRejected);
  assert(box.Submit(rgba, 12, INT_MAX, INT_MAX, 4) == Result::kRejected);
  const auto last = box.Read(&w, &h);
  assert(last[0] == 22 && w == 3 && h == 1);
  assert(last == box.Read(&w, &h) && last[0] == 22);
  const auto stats = box.Snapshot();
  assert(stats.posted == 3 && stats.replaced == 1);
  assert(stats.first_wait_us == first_stats.first_wait_us);
  assert(stats.first_wait_us <= stats.peak_wait_us);
  assert(stats.consumed == 2 && stats.repaints == 1);
  assert(box.Submit(rgba, 12, 1, 1, 4) == Result::kNotify);
  box.Close();
  assert(box.Submit(rgba, 12, 1, 1, 4) == Result::kRejected);
  assert(box.Read(&w, &h) == blank && w == 1 && h == 1);
}

static void SlowPaint() {
  RgbaMailbox box(true);
  constexpr size_t kTotal = 20000;
  std::atomic<bool> done{false};
  std::thread writer([&]() {
    std::array<uint32_t, 256> f;
    for (uint32_t i = 1; i <= kTotal; ++i) {
      f.fill(i);
      auto r = box.Submit(reinterpret_cast<const uint8_t*>(f.data()),
                          sizeof(f), 16, 16, 4);
      assert(r != Result::kRejected);
    }
    done.store(true);
  });
  uint32_t last = 0;
  for (;;) {
    bool final_read = done.load();
    uint32_t w, h;
    const auto bytes = box.Read(&w, &h);
    if (w == 16 && h == 16) {
      std::array<uint32_t, 256> copy;
      std::this_thread::yield();
      std::memcpy(copy.data(), bytes, sizeof(copy));
      assert(copy[0] >= last);
      for (auto word : copy) assert(word == copy[0]);
      last = copy[0];
    }
    if (final_read) break;
  }
  writer.join();
  assert(last == kTotal);
  const auto stats = box.Snapshot();
  assert(stats.posted == kTotal && stats.consumed + stats.replaced == kTotal);
}

int main() {
  RepeatedPaintAndResize();
  SlowPaint();
  return 0;
}
