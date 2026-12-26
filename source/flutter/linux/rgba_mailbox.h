// Copyright GeodomDesk contributors. See the repository LICENSE.
#ifndef GEODOMDESK_LINUX_RGBA_MAILBOX_H_
#define GEODOMDESK_LINUX_RGBA_MAILBOX_H_

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <memory>
#include <mutex>
#include <new>
#include <utility>

// One writer and Flutter's raster thread. A pending image can be replaced;
// the image handed to Flutter must not change until the next raster callback.
// The two allocations are reused at constant resolution.
class RgbaMailbox {
 public:
  enum class Result { kRejected, kNotify, kReplaced };

  struct Stats {
    uint64_t posted = 0, replaced = 0, consumed = 0, repaints = 0;
    uint64_t first_wait_us = 0, peak_wait_us = 0;
  };

  explicit RgbaMailbox(bool trace = false) : trace_(trace) {}

  Stats Snapshot() {
    std::lock_guard<std::mutex> lock(mutex_);
    return stats_;
  }

  Result Submit(const uint8_t* data, size_t length, int width, int height,
                int alignment) {
    if (!data || width <= 0 || height <= 0 || alignment < 0 ||
        (alignment > 0 && (alignment & (alignment - 1)) != 0)) {
      return Result::kRejected;
    }
    const size_t mask = alignment ? static_cast<size_t>(alignment - 1) : 0;
    if (static_cast<size_t>(width) > (SIZE_MAX - mask) / 4) {
      return Result::kRejected;
    }
    const size_t row = static_cast<size_t>(width) * 4;
    const size_t stride = (row + mask) & ~mask;
    if (length < row || static_cast<size_t>(height - 1) > (length - row) / stride) {
      return Result::kRejected;
    }
    const size_t size = row * height;
    std::lock_guard<std::mutex> lock(mutex_);
    if (closed_) return Result::kRejected;
    if (back_.size != size) {
      std::unique_ptr<uint8_t[]> bytes(new (std::nothrow) uint8_t[size]);
      if (!bytes) return Result::kRejected;
      back_.bytes = std::move(bytes);
      back_.size = size;
    }
    if (row == stride) {
      std::memcpy(back_.bytes.get(), data, size);
    } else {
      for (int y = 0; y < height; ++y) {
        std::memcpy(back_.bytes.get() + y * row, data + y * stride, row);
      }
    }
    back_.width = width;
    back_.height = height;
    const bool notify = !pending_;
    if (trace_) {
      // Measure the wait from the first pending submission. Replacing the
      // pending pixels must not hide a long pause in the raster thread.
      if (notify) pending_since_ = Clock::now();
      ++stats_.posted;
      if (!notify) ++stats_.replaced;
    }
    pending_ = true;
    return notify ? Result::kNotify : Result::kReplaced;
  }

  // Repeat paints return a complete frame too. Never report success with
  // an unset output pointer (resize, expose, first paint or teardown).
  const uint8_t* Read(uint32_t* width, uint32_t* height) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (pending_) {
      std::swap(front_, back_);
      pending_ = false;
      if (trace_) {
        const uint64_t wait = std::chrono::duration_cast<std::chrono::microseconds>(
            Clock::now() - pending_since_).count();
        if (!stats_.consumed) stats_.first_wait_us = wait;
        if (wait > stats_.peak_wait_us) stats_.peak_wait_us = wait;
        ++stats_.consumed;
      }
    } else if (trace_ && !closed_ && front_.bytes) {
      ++stats_.repaints;
    }
    if (closed_ || !front_.bytes) {
      static const uint8_t clear[] = {0, 0, 0, 0};
      *width = *height = 1;
      return clear;
    }
    *width = front_.width;
    *height = front_.height;
    return front_.bytes.get();
  }

  void Close() {
    std::lock_guard<std::mutex> lock(mutex_);
    closed_ = true;
    pending_ = false;
  }

 private:
  struct Frame {
    std::unique_ptr<uint8_t[]> bytes;
    size_t size = 0;
    uint32_t width = 0, height = 0;
  };
  std::mutex mutex_;
  const bool trace_;
  using Clock = std::chrono::steady_clock;
  Clock::time_point pending_since_;
  Stats stats_;
  Frame front_, back_;
  bool pending_ = false;
  bool closed_ = false;
};

#endif  // GEODOMDESK_LINUX_RGBA_MAILBOX_H_
