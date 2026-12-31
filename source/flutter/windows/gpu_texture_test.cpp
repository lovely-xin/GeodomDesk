#include <d3d11.h>
#include <flutter/texture_registrar.h>
#include <wrl/client.h>

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <utility>
#include <vector>

#include "d3d11_output.h"

using flutter_gpu_texture_renderer::D3D11Output;
using Microsoft::WRL::ComPtr;

extern "C" int GeodomDeskSetGpuTexture(void*, void*);

// Deliberately separate the raster read from unregister completion.
struct Registrar final : flutter::TextureRegistrar {
  flutter::TextureVariant* variant = nullptr;
  std::function<void()> done;
  std::atomic<int> posted{0};
  std::atomic<bool> notify{true};

  // An early raster read may sample the previous color. Only a fresh
  // notification allows another read. Never retry on a timer alone.
  bool WaitForPost(int before) const {
    const auto end = GetTickCount64() + 500;
    while (posted == before && GetTickCount64() < end) Sleep(1);
    return posted > before;
  }

  int64_t RegisterTexture(flutter::TextureVariant* texture) override {
    variant = texture;
    return 7;
  }
  bool MarkTextureFrameAvailable(int64_t id) override {
    ++posted;
    return notify && id == 7;
  }
  bool UnregisterTexture(int64_t) override { return false; }
  void UnregisterTexture(int64_t, std::function<void()> callback) override {
    done = std::move(callback);
  }
  const FlutterDesktopGpuSurfaceDescriptor* Read() {
    return std::get<flutter::GpuSurfaceTexture>(*variant).ObtainDescriptor(0, 0);
  }
};

ComPtr<ID3D11Texture2D> MakeTexture(ID3D11Device* device, UINT width,
                                  UINT height, uint32_t color) {
  D3D11_TEXTURE2D_DESC desc{};
  desc.Width = width;
  desc.Height = height;
  desc.MipLevels = desc.ArraySize = desc.SampleDesc.Count = 1;
  desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
  desc.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
  desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED;
  ComPtr<ID3D11Texture2D> tex;
  std::vector<uint32_t> pixels(width * height, color);
  D3D11_SUBRESOURCE_DATA data{pixels.data(), width * 4, 0};
  if (FAILED(device->CreateTexture2D(&desc, &data, &tex))) return nullptr;
  return tex;
}

// Keep the reader's view open across updates, just as the renderer can.
// Reopening a resource after every notification can hide an unfinished copy.
struct PixelReader {
  ComPtr<ID3D11Texture2D> shared;
  ComPtr<ID3D11Texture2D> pixel;
  ComPtr<ID3D11DeviceContext> context;

  bool Open(ID3D11Device* reader, const FlutterDesktopGpuSurfaceDescriptor* frame) {
    if (!frame || !frame->handle ||
        FAILED(reader->OpenSharedResource(frame->handle, IID_PPV_ARGS(&shared)))) {
      return false;
    }
    D3D11_TEXTURE2D_DESC desc{};
    shared->GetDesc(&desc);
    if (desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM ||
        desc.Width != frame->width || desc.Height != frame->height) {
      return false;
    }
    desc.Width = desc.Height = 1;
    desc.Usage = D3D11_USAGE_STAGING;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    desc.BindFlags = desc.MiscFlags = 0;
    reader->GetImmediateContext(&context);
    return SUCCEEDED(reader->CreateTexture2D(&desc, nullptr, &pixel));
  }

  bool Matches(uint32_t color) const {
    const D3D11_BOX box{0, 0, 0, 1, 1, 1};
    context->CopySubresourceRegion(pixel.Get(), 0, 0, 0, 0, shared.Get(), 0, &box);
    D3D11_MAPPED_SUBRESOURCE mapping{};
    if (FAILED(context->Map(pixel.Get(), 0, D3D11_MAP_READ, 0, &mapping))) {
      return false;
    }
    uint32_t actual;
    std::memcpy(&actual, mapping.pData, sizeof(actual));
    context->Unmap(pixel.Get(), 0);
    return actual == color;
  }
};

bool HasColor(ID3D11Device* reader,
              const FlutterDesktopGpuSurfaceDescriptor* frame, uint32_t color) {
  PixelReader sample;
  return sample.Open(reader, frame) && sample.Matches(color);
}

#define CHECK(condition)                                        \
  do {                                                          \
    if (!(condition)) {                                         \
      std::fprintf(stderr, "Line %d: %s\n", __LINE__, #condition); \
      return 1;                                                 \
    }                                                           \
  } while (false)

int main() {
  const auto create_device = [](D3D_DRIVER_TYPE driver) {
    ComPtr<ID3D11Device> device;
    D3D11CreateDevice(nullptr, driver, nullptr, 0, nullptr, 0,
                      D3D11_SDK_VERSION, &device, nullptr, nullptr);
    return device;
  };
  auto driver = D3D_DRIVER_TYPE_HARDWARE;
  auto device = create_device(driver);
  if (!device) {
    driver = D3D_DRIVER_TYPE_WARP;
    device = create_device(driver);
  }
  auto reader = create_device(driver);
  CHECK(device && reader);
  constexpr uint32_t green = 0xff12ca41, blue = 0xff542bce, orange = 0xffe77039;
  auto a = MakeTexture(device.Get(), 1920, 1080, green);
  auto b = MakeTexture(device.Get(), 1600, 900, blue);
  auto c = MakeTexture(device.Get(), 1600, 900, orange);
  CHECK(a && b && c);

  constexpr int kChanges = 32;
  Registrar registrar, other;
  D3D11Output secondary(&other);
  CHECK(secondary.SetTexture(b.Get()));
  CHECK(HasColor(reader.Get(), other.Read(), blue));
  {
    D3D11Output output(&registrar);
    CHECK(!registrar.Read());
    CHECK(!GeodomDeskSetGpuTexture(&output, nullptr));
    CHECK(GeodomDeskSetGpuTexture(&output, a.Get()));
    const auto* first = registrar.Read();
    CHECK(first && first->handle && first->visible_width == 1920);
    const auto handle = first->handle;

    // The next frame arrives while Flutter still owns the old description.
    CHECK(GeodomDeskSetGpuTexture(&output, b.Get()));
    CHECK(first->handle == handle && first->visible_width == 1920 &&
          first->visible_height == 1080);
    CHECK(HasColor(reader.Get(), first, green));
    const auto* second = registrar.Read();
    CHECK(second && second->handle && second->handle != handle);
    CHECK(second->width == 1600 && second->height == 900);
    const auto reused = second->handle;
    PixelReader cached;
    CHECK(cached.Open(reader.Get(), second) && cached.Matches(blue));
    for (int i = 0; i < kChanges; ++i) {
      const bool to_orange = i % 2 == 0;
      const auto color = to_orange ? orange : blue;
      const int previous = registrar.posted;
      CHECK(output.SetTexture(to_orange ? c.Get() : b.Get()));
      const int posted = registrar.posted;
      CHECK(posted > previous);
      const auto* same = registrar.Read();
      CHECK(same && same->handle == reused);
      if (!cached.Matches(color)) {
        CHECK(registrar.WaitForPost(posted));
        CHECK(registrar.Read() == same && cached.Matches(color));
      }
    }
    CHECK(HasColor(reader.Get(), other.Read(), blue));

    registrar.notify = false;
    CHECK(!GeodomDeskSetGpuTexture(&output, a.Get()));
    registrar.notify = true;
    CHECK(GeodomDeskSetGpuTexture(&output, a.Get()));
  }
  CHECK(registrar.done && registrar.posted >= 4 + kChanges &&
        registrar.posted <= 4 + 2 * kChanges);
  const auto* last = registrar.Read();
  CHECK(last && last->handle && last->width == 1920 && last->height == 1080);
  CHECK(HasColor(reader.Get(), last, green));
  CHECK(other.posted == 1 && HasColor(reader.Get(), other.Read(), blue));
  registrar.done();
  registrar.done = nullptr;
  return 0;
}
