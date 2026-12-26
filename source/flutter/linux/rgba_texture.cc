// Linux implementation of the existing texture_rgba_renderer channel and
// Rust FFI. The stock Linux plugin drops writes while a paint is pending.
#include <flutter_linux/flutter_linux.h>

#include <climits>
#include <cstdint>
#include <cstring>
#include <memory>
#include <mutex>
#include <unordered_map>
#include <utility>

#include "rgba_mailbox.h"

namespace {

bool TraceEnabled() {
  static const bool enabled =
      g_strcmp0(g_getenv("GEODOMDESK_MEDIA_TRACE"), "1") == 0;
  return enabled;
}

// The raster thread owns the read side. GObject does not run C++ member
// constructors, so allocate and destroy the mailbox explicitly.
struct DeskPixels {
  FlPixelBufferTexture parent;
  RgbaMailbox* frames;
};
struct DeskPixelsClass {
  FlPixelBufferTextureClass parent;
};
G_DEFINE_TYPE(DeskPixels, desk_pixels, fl_pixel_buffer_texture_get_type())

void desk_pixels_init(DeskPixels* self) {
  self->frames = new RgbaMailbox(TraceEnabled());
}

void desk_pixels_class_init(DeskPixelsClass* klass) {
  G_OBJECT_CLASS(klass)->finalize = [](GObject* object) {
    delete reinterpret_cast<DeskPixels*>(object)->frames;
    G_OBJECT_CLASS(desk_pixels_parent_class)->finalize(object);
  };
  FL_PIXEL_BUFFER_TEXTURE_CLASS(klass)->copy_pixels =
      [](FlPixelBufferTexture* texture, const uint8_t** data, uint32_t* width,
         uint32_t* height, GError**) -> gboolean {
    *data = reinterpret_cast<DeskPixels*>(texture)->frames->Read(width, height);
    return TRUE;
  };
}

// The platform thread owns the GObjects. Closing a display removes its
// publication handle before unregistering. A writer which already acquired
// this sink either finishes first or observes a closed sink.
struct Sink {
  FlTextureRegistrar* registrar;
  DeskPixels* texture = nullptr;
  bool retry_notify = false;
  std::mutex mutex;
  uintptr_t handle = 0;
  gint64 report_at = 0;

  // Sample cumulative totals on the producer, never log on the raster thread.
  // Consumed means Flutter fetched new pixels, not physical scan-out.
  void Report(DeskPixels* source, bool final_sample) {
    if (!TraceEnabled()) return;
    const auto now = g_get_monotonic_time();
    if (!final_sample && now < report_at) return;
    report_at = now + G_USEC_PER_SEC;
    const auto s = source->frames->Snapshot();
    g_printerr("video texture handle=%" G_GUINT64_FORMAT " time_us=%" G_GINT64_FORMAT
               " posted=%" G_GUINT64_FORMAT " replaced=%" G_GUINT64_FORMAT
               " consumed=%" G_GUINT64_FORMAT " repaints=%" G_GUINT64_FORMAT
               " first_wait_us=%" G_GUINT64_FORMAT " peak_wait_us=%" G_GUINT64_FORMAT "\n",
               static_cast<guint64>(handle), now, static_cast<guint64>(s.posted),
               static_cast<guint64>(s.replaced), static_cast<guint64>(s.consumed),
               static_cast<guint64>(s.repaints), static_cast<guint64>(s.first_wait_us),
               static_cast<guint64>(s.peak_wait_us));
  }

  bool Post(const uint8_t* data, size_t len, int w, int h, int align) {
    std::lock_guard<std::mutex> lock(mutex);
    if (!texture) return false;
    auto result = texture->frames->Submit(data, len, w, h, align);
    if (result == RgbaMailbox::Result::kRejected) return false;
    Report(texture, false);
    // Keep one outstanding paint request. If the engine could not enqueue
    // it, let the next submission signal again even with a pending frame.
    if (result == RgbaMailbox::Result::kReplaced && !retry_notify) return true;
    retry_notify = !fl_texture_registrar_mark_texture_frame_available(
        registrar, FL_TEXTURE(texture));
    return !retry_notify;
  }

  void Close() {
    DeskPixels* old;
    {
      std::lock_guard<std::mutex> lock(mutex);
      old = std::exchange(texture, nullptr);
    }
    if (!old) return;
    Report(old, true);
    old->frames->Close();
    fl_texture_registrar_unregister_texture(registrar, FL_TEXTURE(old));
    g_object_unref(old);
  }
};

// The Rust side round-trips this opaque value. A delayed frame for a closed
// tab must never write through a stale pointer to a new tab.
std::mutex handles_mutex;
std::unordered_map<uintptr_t, std::shared_ptr<Sink>> handles;
uintptr_t next_handle = 0;

bool publish(uintptr_t handle, const uint8_t* data, size_t len, int w, int h,
             int align) {
  std::shared_ptr<Sink> sink;
  {
    std::lock_guard<std::mutex> lock(handles_mutex);
    auto it = handles.find(handle);
    if (it == handles.end()) return false;
    sink = it->second;
  }
  return sink->Post(data, len, w, h, align);
}

struct Channel {
  explicit Channel(FlTextureRegistrar* owner) : registrar(owner) {
    g_object_ref(registrar);
  }
  ~Channel() {
    while (!keys.empty()) Close(keys.begin()->first);
    g_object_unref(registrar);
  }

  int64_t Create(int64_t key) {
    if (keys.count(key)) return -1;
    auto sink = std::make_shared<Sink>();
    sink->registrar = registrar;
    sink->texture = static_cast<DeskPixels*>(
        g_object_new(desk_pixels_get_type(), nullptr));
    auto texture = FL_TEXTURE(sink->texture);
    if (!fl_texture_registrar_register_texture(registrar, texture)) {
      g_object_unref(texture);
      return -1;
    }
    const auto id = fl_texture_get_id(texture);
    std::lock_guard<std::mutex> lock(handles_mutex);
    do {
      ++next_handle;
    } while (!next_handle || handles.count(next_handle));
    sink->handle = next_handle;
    handles.emplace(next_handle, std::move(sink));
    keys.emplace(key, next_handle);
    return id;
  }

  uintptr_t Handle(int64_t key) const {
    auto it = keys.find(key);
    return it == keys.end() ? 0 : it->second;
  }

  bool Close(int64_t key) {
    auto handle = Handle(key);
    if (!handle) return false;
    keys.erase(key);
    std::shared_ptr<Sink> sink;
    {
      std::lock_guard<std::mutex> lock(handles_mutex);
      auto it = handles.find(handle);
      if (it == handles.end()) return false;
      sink = std::move(it->second);
      handles.erase(it);
    }
    sink->Close();
    return true;
  }

  FlTextureRegistrar* registrar;
  std::unordered_map<int64_t, uintptr_t> keys;
};

int dimension(FlValue* args, const char* name) {
  auto v = fl_value_lookup_string(args, name);
  if (!v || fl_value_get_type(v) != FL_VALUE_TYPE_INT) return -1;
  auto n = fl_value_get_int(v);
  return (n >= 0 && n <= INT_MAX) ? static_cast<int>(n) : -1;
}

void on_method(FlMethodChannel*, FlMethodCall* call, gpointer user_data) {
  auto channel = static_cast<Channel*>(user_data);
  auto args = fl_method_call_get_args(call);
  auto name = fl_method_call_get_name(call);
  auto k = args && fl_value_get_type(args) == FL_VALUE_TYPE_MAP
               ? fl_value_lookup_string(args, "key")
               : nullptr;
  if (!k || fl_value_get_type(k) != FL_VALUE_TYPE_INT) {
    fl_method_call_respond_not_implemented(call, nullptr);
    return;
  }
  const int64_t key = fl_value_get_int(k);
  g_autoptr(FlValue) result = nullptr;
  if (std::strcmp(name, "createTexture") == 0) {
    result = fl_value_new_int(channel->Create(key));
  } else if (std::strcmp(name, "getTexturePtr") == 0) {
    result = fl_value_new_int(channel->Handle(key));
  } else if (std::strcmp(name, "closeTexture") == 0) {
    result = fl_value_new_bool(channel->Close(key));
  } else if (std::strcmp(name, "onRgba") == 0) {
    auto data = fl_value_lookup_string(args, "data");
    result = fl_value_new_bool(
        data && fl_value_get_type(data) == FL_VALUE_TYPE_UINT8_LIST &&
        publish(channel->Handle(key), fl_value_get_uint8_list(data),
                fl_value_get_length(data), dimension(args, "width"),
                dimension(args, "height"), dimension(args, "stride_align")));
  } else {
    fl_method_call_respond_not_implemented(call, nullptr);
    return;
  }
  fl_method_call_respond_success(call, result, nullptr);
}

}  // namespace

extern "C" G_MODULE_EXPORT void
texture_rgba_renderer_plugin_register_with_registrar(FlPluginRegistrar* registrar) {
  g_autoptr(FlStandardMethodCodec) codec = fl_standard_method_codec_new();
  g_autoptr(FlMethodChannel) channel = fl_method_channel_new(
      fl_plugin_registrar_get_messenger(registrar), "texture_rgba_renderer",
      FL_METHOD_CODEC(codec));
  fl_method_channel_set_method_call_handler(
      channel, on_method,
      new Channel(fl_plugin_registrar_get_texture_registrar(registrar)),
      [](gpointer data) { delete static_cast<Channel*>(data); });
}

extern "C" G_MODULE_EXPORT void FlutterRgbaRendererPluginOnRgba(
    void* handle, const uint8_t* data, int len, int width, int height, int align) {
  if (len > 0) {
    publish(reinterpret_cast<uintptr_t>(handle), data, len, width, height, align);
  }
}
