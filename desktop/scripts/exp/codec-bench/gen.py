# M3 设计小实验（SPEC-RS §18.12）：生成类屏幕画面，见 bench.sh
# 生成 1920x1080 60fps 共 300 帧的「类屏幕」画面（浅底+等宽文字滚动+移动的窗口），输出 rgb24 原始流到 stdout
import sys, math
from PIL import Image, ImageDraw, ImageFont
W, H, N = 1920, 1080, int(sys.argv[1]) if len(sys.argv) > 1 else 300
try:
    font = ImageFont.truetype('/System/Library/Fonts/Menlo.ttc', 15)
except Exception:
    font = ImageFont.load_default()
lines = ['%04d  fn handle(evt: InputEvent, from: &str) -> Result<(), String> { let x = evt.x * 1920.0; /* 注释 %d */ }' % (i, i * 7) for i in range(400)]
base = Image.new('RGB', (W, H + 22 * 400), (246, 246, 246))
d = ImageDraw.Draw(base)
for i, l in enumerate(lines):
    d.text((12, i * 22), l, fill=(30, 30, 30), font=font)
out = sys.stdout.buffer
for n in range(N):
    t = n / 60
    off = int(t * 240) % (22 * 300)  # 滚动 240px/s
    im = base.crop((0, off, W, off + H))
    dd = ImageDraw.Draw(im)
    x = int((math.sin(t) * 0.5 + 0.5) * (W - 700)); y = int((math.cos(t * 0.7) * 0.5 + 0.5) * (H - 460))
    dd.rectangle((x, y, x + 700, y + 460), fill=(255, 255, 255), outline=(0, 120, 255), width=2)
    dd.rectangle((x, y, x + 700, y + 34), fill=(0, 120, 255))
    dd.text((x + 16, y + 60), 'Window frame %d' % n, fill=(0, 0, 0), font=font)
    out.write(im.tobytes())
