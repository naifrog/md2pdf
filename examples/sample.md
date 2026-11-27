# 拼图装置视觉方案

在 A4 纸上半区随机摆放碎片，装置自动搬运到下半区拼成目标矩形。核心链路是 **相机采集 → 轮廓提取 → 位姿求解 → 串口下发**，延迟目标小于 200 ms。

## 轮廓提取

先做灰度化与自适应阈值，再用 `findContours` 取外轮廓，多边形逼近后得到顶点序列：

```cpp
std::vector<cv::Point> approx;
cv::approxPolyDP(contour, approx, 3.0, true);
if (approx.size() >= 3 && approx.size() <= 5) {
    candidates.push_back(approx);  // 碎片至多 5 条边
}
```

> [!note] 顶点误差
> 赛题要求拼接顶点误差不超过 2 cm，实测相机标定后重投影误差约 0.4 mm，余量充足。

> [!warning] 光照
> 现场灯光不可控，阈值不要写死，用 Otsu 或自适应阈值兜底。

## 参数表

| 项目 | 数值 | 备注 |
|---|---|---|
| 图像分辨率 | 1920×1080 | 定焦相机 |
| 帧率 | 30 fps | USB 2.0 |
| 单帧处理 | 约 35 ms | 香橙派实测 |
| 拼接精度 | ±1.2 mm | 标定后 |

## 待办

- [x] 相机标定
- [x] 轮廓提取原型
- [ ] 扑克牌面纹理对应
- [ ] 2 分钟内完成白色碎片拼接

普通引用块长这样：

> 把复杂的事情做对，比把简单的事情做快更重要。

更多细节见 [OpenCV 文档](https://docs.opencv.org/)，行内代码如 `cv::Mat` 也要渲染正常。English text mixes with 中文 without extra spacing issues, line height stays comfortable for long paragraphs that wrap across multiple lines in the final PDF layout.
