#include "d3d11_output.h"

#include <dxgi1_2.h>

#include <chrono>
#include <unordered_map>

namespace flutter_gpu_texture_renderer {
namespace {

// Flutter can read the visible dimensions after opening the shared handle.
// Keep both the descriptor and its D3D resource until the next raster read.
struct Surface {
  ComPtr<ID3D11Texture2D> texture;
  FlutterDesktopGpuSurfaceDescriptor descriptor{};
};

class Output {
 public:
  ~Output() {
    if (wait_) CloseThreadpoolWait(wait_);
  }

  const FlutterDesktopGpuSurfaceDescriptor* Read() {
    std::lock_guard<std::mutex> readable(surface_mutex_);
    // A raster read before the GPU finishes can sample the previous frame.
    // Only that case needs another notification after the copy completes.
    if (pending_ && WaitForSingleObject(pending_.get(), 0) == WAIT_TIMEOUT) {
      retry_ = true;
      WatchCopy();
    }
    if (reading_.texture != published_.texture) reading_ = published_;
    return reading_.texture ? &reading_.descriptor : nullptr;
  }

  bool Submit(ID3D11Texture2D* source) {
    std::lock_guard<std::mutex> writer(writer_mutex_);
    if (!registrar) return false;

    D3D11_TEXTURE2D_DESC desc{};
    source->GetDesc(&desc);
    ComPtr<ID3D11Device> device;
    source->GetDevice(&device);
    if (!device) return false;

    Event ready;
    if (device != device_ || published_.descriptor.width != desc.Width ||
        published_.descriptor.height != desc.Height) {
      Surface next;
      ComPtr<IDXGIResource> resource;
      auto& info = next.descriptor;
      if (FAILED(device->CreateTexture2D(&desc, nullptr, &next.texture)) ||
          FAILED(next.texture.As(&resource)) ||
          FAILED(resource->GetSharedHandle(&info.handle)) || !info.handle) {
        return false;
      }
      info.struct_size = sizeof(info);
      info.width = info.visible_width = desc.Width;
      info.height = info.visible_height = desc.Height;
      info.format = kFlutterDesktopPixelFormatBGRA8888;
      if (!CopyFrame(device.Get(), next.texture.Get(), source, ready)) return false;
      // A new handle must be readable the first time Flutter opens it.
      if (ready && (WaitForSingleObject(ready.get(), 50) != WAIT_OBJECT_0 ||
                    FAILED(device->GetDeviceRemovedReason()))) {
        return false;
      }
      device_ = device;
      std::lock_guard<std::mutex> readable(surface_mutex_);
      pending_.reset();
      retry_ = false;
      published_ = std::move(next);
    } else {
      if (!wait_ || !CopyFrame(device.Get(), published_.texture.Get(), source,
                               ready)) {
        return false;
      }
      std::lock_guard<std::mutex> readable(surface_mutex_);
      pending_ = std::move(ready);
      retry_ = false;
    }
    if (registrar->MarkTextureFrameAvailable(id)) return true;
    std::lock_guard<std::mutex> readable(surface_mutex_);
    retry_ = false;
    pending_.reset();
    return false;
  }

  void Detach() {
    {
      std::lock_guard<std::mutex> writer(writer_mutex_);
      registrar = nullptr;
      std::lock_guard<std::mutex> readable(surface_mutex_);
      pending_.reset();
      retry_ = false;
    }
    // A queued callback can take writer_mutex_. Drain outside both locks
    // before unregistering. Later raster reads cannot arm another wait.
    if (wait_) {
      SetThreadpoolWait(wait_, nullptr, nullptr);
      WaitForThreadpoolWaitCallbacks(wait_, TRUE);
    }
  }

  flutter::TextureRegistrar* registrar = nullptr;
  int64_t id = -1;

 private:
  struct CloseEvent {
    void operator()(HANDLE value) const { CloseHandle(value); }
  };
  using Event = std::unique_ptr<void, CloseEvent>;

  static bool CopyFrame(ID3D11Device* device, ID3D11Texture2D* target,
                        ID3D11Texture2D* source, Event& ready) {
    ComPtr<ID3D11DeviceContext> context;
    device->GetImmediateContext(&context);
    context->CopyResource(target, source);
    ComPtr<IDXGIDevice2> queue;
    if (SUCCEEDED(device->QueryInterface(IID_PPV_ARGS(&queue)))) {
      ready.reset(CreateEventW(nullptr, TRUE, FALSE, nullptr));
      if (!ready) return false;
      const auto hr = queue->EnqueueSetEvent(ready.get());
      if (hr != E_NOTIMPL) return SUCCEEDED(hr);
      ready.reset();
    }

    // The Windows 7 platform update exposes DXGI 1.2 without this event.
    D3D11_QUERY_DESC desc{D3D11_QUERY_EVENT, 0};
    ComPtr<ID3D11Query> query;
    if (FAILED(device->CreateQuery(&desc, &query))) return false;
    context->End(query.Get());
    context->Flush();
    using Clock = std::chrono::steady_clock;
    const auto start = Clock::now();
    for (;;) {
      const auto status = context->GetData(query.Get(), nullptr, 0,
                                           D3D11_ASYNC_GETDATA_DONOTFLUSH);
      if (status == S_OK) return true;
      const auto elapsed = Clock::now() - start;
      if (status != S_FALSE || elapsed >= std::chrono::milliseconds(50)) {
        return false;
      }
      if (elapsed < std::chrono::microseconds(500)) {
        SwitchToThread();
      } else {
        Sleep(1);
      }
    }
  }

  // Under surface_mutex_. Keep the handle alive until its wait fires.
  // A burst retains at most the watched copy and the newest submission.
  void WatchCopy() {
    if (watching_) return;
    watching_ = std::move(pending_);
    SetThreadpoolWait(wait_, watching_.get(), nullptr);
  }

  static void CALLBACK Ready(PTP_CALLBACK_INSTANCE, void* arg, PTP_WAIT,
                             TP_WAIT_RESULT) {
    static_cast<Output*>(arg)->RetryAfterCopy();
  }

  void RetryAfterCopy() {
    std::lock_guard<std::mutex> writer(writer_mutex_);
    {
      std::lock_guard<std::mutex> readable(surface_mutex_);
      watching_.reset();
      if (!retry_ || !registrar) return;
      if (pending_ && WaitForSingleObject(pending_.get(), 0) == WAIT_TIMEOUT) {
        WatchCopy();
        return;
      }
      retry_ = false;
      pending_.reset();
    }
    // Device removal also signals a DXGI completion event.
    if (SUCCEEDED(device_->GetDeviceRemovedReason())) {
      registrar->MarkTextureFrameAvailable(id);
    }
  }

  // Never hold the raster lock across a GPU copy or a Flutter notification.
  std::mutex writer_mutex_;
  std::mutex surface_mutex_;
  ComPtr<ID3D11Device> device_;
  PTP_WAIT wait_ = CreateThreadpoolWait(Ready, this, nullptr);
  Event pending_;
  Event watching_;
  bool retry_ = false;
  Surface published_;
  Surface reading_;
};

// The Dart channel passes an opaque output pointer. Resolve it without
// dereferencing a window that may already have closed on the platform thread.
std::mutex outputs_mutex;
std::unordered_map<void*, std::shared_ptr<Output>> outputs;

bool Submit(void* key, void* texture) {
  if (!texture) return false;
  std::shared_ptr<Output> output;
  {
    std::lock_guard<std::mutex> lock(outputs_mutex);
    const auto it = outputs.find(key);
    if (it == outputs.end()) return false;
    output = it->second;
  }
  return output->Submit(static_cast<ID3D11Texture2D*>(texture));
}

}  // namespace

D3D11Output::D3D11Output(flutter::TextureRegistrar* registrar)
    : texture_registrar_(registrar), texture_id_(-1) {
  if (!registrar) return;
  auto output = std::make_shared<Output>();
  variant_ = std::make_unique<flutter::TextureVariant>(
      flutter::GpuSurfaceTexture(
          kFlutterDesktopGpuSurfaceTypeDxgiSharedHandle,
          [output](size_t, size_t) { return output->Read(); }));
  texture_id_ = registrar->RegisterTexture(variant_.get());
  if (texture_id_ < 0) return;
  output->registrar = registrar;
  output->id = texture_id_;
  std::lock_guard<std::mutex> lock(outputs_mutex);
  outputs.emplace(this, std::move(output));
}

D3D11Output::~D3D11Output() {
  if (texture_id_ < 0) return;
  std::shared_ptr<Output> output;
  {
    std::lock_guard<std::mutex> lock(outputs_mutex);
    auto removed = outputs.extract(this);
    if (removed.empty()) return;
    output = std::move(removed.mapped());
  }
  output->Detach();
  // Raster callbacks may outlive their window. Keep the callback and its
  // surfaces alive until Flutter has actually retired the texture.
  std::shared_ptr<flutter::TextureVariant> keep(std::move(variant_));
  texture_registrar_->UnregisterTexture(texture_id_, [keep] {});
}

bool D3D11Output::SetTexture(void* texture) {
  return Submit(this, texture);
}

}  // namespace flutter_gpu_texture_renderer

extern "C" __declspec(dllexport) int GeodomDeskSetGpuTexture(void* output,
                                                             void* texture) {
  return flutter_gpu_texture_renderer::Submit(output, texture) ? 1 : 0;
}
