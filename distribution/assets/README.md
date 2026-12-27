# GeodomDesk 图标

母版为内置图像生成工具制作的 RGBA 图像。导出环境需安装 Pillow。在 `distribution/` 下将母版路径传给[导出脚本](../tools/export_icons.py)。

```sh
python3 tools/export_icons.py assets/icon-master.png
```

脚本按透明度计算图形边界，居中放到 512 × 512 画布上。启动图标 `assets/geodomdesk.png` 的内容框为 450 像素。窗口、任务栏和托盘使用的 `assets/geodomdesk.ico` 内容框为 500 像素，包含 16、20、24、32、40、48、64、96、128 和 256 像素各档。Windows 创建窗口或 DPI 变化时按需加载大小图标。“关于”页使用独立的公司字标。
