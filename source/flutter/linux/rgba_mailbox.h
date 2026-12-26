// Copyright GeodomDesk contributors. See the repository LICENSE.
#ifndef GEODOMDESK_LINUX_RGBA_MAILBOX_H_
#define GEODOMDESK_LINUX_RGBA_MAILBOX_H_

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
  Frame front_, back_;
  bool pending_ = false;
  bool closed_ = false;
};

#endif  // GEODOMDESK_LINUX_RGBA_MAILBOX_H_
