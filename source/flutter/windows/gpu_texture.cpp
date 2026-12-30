#include "d3d11_output.h"

// The caller holds the renderer lock through submission. Both pointers
// belong to this frame and must not be retained by the bridge.
extern "C" __declspec(dllexport) int GeodomDeskSetGpuTexture(void* output,
                                                             void* texture) {
  auto* renderer = static_cast<flutter_gpu_texture_renderer::D3D11Output*>(output);
  return renderer && texture && renderer->SetTexture(texture) ? 1 : 0;
}
