import 'package:flutter/material.dart';
import 'dart:math' as math;

const radius = BorderRadius.all(Radius.circular(14));
const gap = SizedBox(width: 10, height: 10);
const heading =
    TextStyle(fontSize: 17, height: 1.4, fontWeight: FontWeight.w700);
const titleLarge =
    TextStyle(fontSize: 24, height: 1.3, fontWeight: FontWeight.w700);

ThemeData linkTheme({Brightness brightness = Brightness.light}) {
  const seed = Color(0xff235edb);
  final dark = brightness == Brightness.dark;
  final colors =
      ColorScheme.fromSeed(seedColor: seed, brightness: brightness).copyWith(
    primary: dark ? const Color(0xffa9c7ff) : seed,
    primaryContainer: dark ? const Color(0xff203d64) : const Color(0xffeaf1ff),
    onSurface: dark ? const Color(0xffe6edf7) : const Color(0xff152841),
    onSurfaceVariant: dark ? const Color(0xffaec1d8) : const Color(0xff566d85),
    outlineVariant: dark ? const Color(0xff35475d) : const Color(0xffdce4ee),
    surface: dark ? const Color(0xff172333) : Colors.white,
    error: dark ? const Color(0xffffaeb7) : const Color(0xffbd3545),
  );
  final shape = RoundedRectangleBorder(borderRadius: BorderRadius.circular(9));
  return ThemeData(
    useMaterial3: true,
    colorScheme: colors,
    scaffoldBackgroundColor:
        dark ? const Color(0xff0f1927) : const Color(0xfff5f8fc),
    dividerTheme: DividerThemeData(color: colors.outlineVariant, space: 1),
    fontFamilyFallback: const [
      'Microsoft YaHei UI',
      'Noto Sans CJK SC',
      'Segoe UI'
    ],
    textTheme: const TextTheme(
        bodyMedium: TextStyle(fontSize: 14, height: 1.5),
        labelLarge: TextStyle(fontSize: 14, fontWeight: FontWeight.w600)),
    filledButtonTheme: FilledButtonThemeData(
        style: FilledButton.styleFrom(
            minimumSize: const Size(60, 42),
            padding: const EdgeInsets.symmetric(horizontal: 17),
            shape: shape)),
    outlinedButtonTheme: OutlinedButtonThemeData(
        style: OutlinedButton.styleFrom(
            minimumSize: const Size(54, 42),
            foregroundColor: colors.onSurface,
            padding: const EdgeInsets.symmetric(horizontal: 14),
            side: BorderSide(color: colors.outlineVariant),
            shape: shape)),
    textButtonTheme:
        TextButtonThemeData(style: TextButton.styleFrom(shape: shape)),
    dialogTheme: DialogTheme(
        backgroundColor: colors.surface,
        surfaceTintColor: Colors.transparent,
        shape: const RoundedRectangleBorder(borderRadius: radius)),
    inputDecorationTheme: InputDecorationTheme(
      isDense: true,
      filled: true,
      fillColor: colors.surface,
      contentPadding: const EdgeInsets.symmetric(horizontal: 13, vertical: 14),
      hintStyle: TextStyle(color: colors.onSurfaceVariant, fontSize: 14),
      labelStyle: TextStyle(color: colors.onSurfaceVariant, fontSize: 14),
      enabledBorder: OutlineInputBorder(
          borderSide: BorderSide(color: colors.outlineVariant),
          borderRadius: BorderRadius.circular(9)),
      focusedBorder: OutlineInputBorder(
          borderSide: BorderSide(color: colors.primary, width: 1.6),
          borderRadius: BorderRadius.circular(9)),
      border: OutlineInputBorder(borderRadius: BorderRadius.circular(9)),
    ),
  );
}

class Panel extends StatelessWidget {
  const Panel(this.child, {this.inset = 20, this.tint, this.border, super.key});
  final Widget child;
  final double inset;
  final Color? tint, border;
  @override
  Widget build(BuildContext context) => Container(
      width: double.infinity,
      padding: EdgeInsets.all(inset),
      decoration: BoxDecoration(
          color: tint ?? Theme.of(context).colorScheme.surface,
          border: Border.all(
              color: border ?? Theme.of(context).colorScheme.outlineVariant),
          borderRadius: radius),
      child: child);
}

class BadgeText extends StatelessWidget {
  const BadgeText(this.label, {this.color, super.key});
  final String label;
  final Color? color;
  @override
  Widget build(BuildContext context) {
    final tone = color ?? Theme.of(context).colorScheme.primary;
    return Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
        decoration: BoxDecoration(
            color: tone.withOpacity(.085),
            borderRadius: BorderRadius.circular(16)),
        child: Row(mainAxisSize: MainAxisSize.min, children: [
          Icon(Icons.circle, size: 7, color: tone),
          const SizedBox(width: 6),
          Text(label,
              style: TextStyle(
                  fontWeight: FontWeight.w600, color: tone, fontSize: 12))
        ]));
  }
}

class Glyph extends StatelessWidget {
  const Glyph(this.icon, {this.color, this.size = 42, super.key});
  final IconData icon;
  final Color? color;
  final double size;
  @override
  Widget build(BuildContext context) {
    final tone = color ?? Theme.of(context).colorScheme.primary;
    return Container(
        width: size,
        height: size,
        decoration: BoxDecoration(
            color: tone.withOpacity(.095),
            borderRadius: BorderRadius.circular(11)),
        alignment: Alignment.center,
        child: Icon(icon, size: size * .53, color: tone));
  }
}

class Wordmark extends StatelessWidget {
  const Wordmark({this.mini = false, super.key});
  final bool mini;
  @override
  Widget build(BuildContext context) =>
      Row(mainAxisSize: MainAxisSize.min, children: [
        Container(
            width: 33,
            height: 33,
            decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(10),
                gradient: const LinearGradient(
                    colors: [Color(0xff1e83fc), Color(0xff214acf)],
                    begin: Alignment.topLeft,
                    end: Alignment.bottomRight)),
            child: Transform.rotate(
                angle: -math.pi / 4,
                child: const Icon(Icons.link_rounded,
                    color: Colors.white, size: 27))),
        if (!mini) ...[
          gap,
          Text.rich(
              TextSpan(text: 'Geodom', children: [
                TextSpan(
                    text: 'Link',
                    style:
                        TextStyle(color: Theme.of(context).colorScheme.primary))
              ]),
              style: const TextStyle(
                  fontWeight: FontWeight.w800,
                  fontSize: 20,
                  letterSpacing: -.5))
        ],
      ]);
}

class LinkArt extends CustomPainter {
  const LinkArt();
  @override
  void paint(Canvas c, Size s) {
    final p = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.2;
    final mid = Offset(s.width * .57, s.height * .5);
    for (double r = 36; r <= 150; r += 19) {
      p.color = Colors.white.withOpacity(.09);
      c.drawCircle(mid, r, p);
    }
    final left = mid + const Offset(-37, -17);
    final right = mid + const Offset(36, 14);
    p
      ..color = const Color(0xff63e2ee)
      ..strokeWidth = 2.8
      ..strokeCap = StrokeCap.round;
    c.drawPath(
        Path()
          ..moveTo(left.dx, left.dy)
          ..cubicTo(left.dx + 40, left.dy, right.dx - 40, right.dy, right.dx,
              right.dy),
        p);
    for (final o in [left, right]) {
      c.save();
      c.translate(o.dx, o.dy);
      p
        ..style = PaintingStyle.fill
        ..color = const Color(0xffb7daff);
      c.drawRRect(
          RRect.fromRectAndRadius(
              const Rect.fromLTWH(-20, -16, 40, 28), const Radius.circular(5)),
          p);
      p..color = const Color(0xff235edb);
      c.drawRRect(
          RRect.fromRectAndRadius(
              const Rect.fromLTWH(-17, -13, 34, 22), const Radius.circular(3)),
          p);
      p
        ..style = PaintingStyle.stroke
        ..strokeWidth = 2.8
        ..color = const Color(0xffb7daff);
      c.drawLine(const Offset(0, 12), const Offset(0, 17), p);
      c.drawLine(const Offset(-9, 17), const Offset(9, 17), p);
      p
        ..color = const Color(0xff80ffd9)
        ..style = PaintingStyle.fill;
      c.drawCircle(const Offset(0, -2), 3.8, p);
      c.restore();
    }
  }

  @override
  bool shouldRepaint(covariant LinkArt oldDelegate) => false;
}

String shortId(String s) => s.length < 12
    ? s
    : s.substring(0, 12).toUpperCase().replaceAllMapped(
        RegExp(r'^(.{4})(.{4})(.{4})$'), (m) => '${m[1]} ${m[2]} ${m[3]}');
String platformFor(String? os) =>
    switch (os) { 'windows' => 'Windows', 'linux' => 'Linux', _ => '正在确认' };
IconData platformIcon(String? os) => os == 'windows'
    ? Icons.window_rounded
    : os == 'linux'
        ? Icons.dns_outlined
        : Icons.computer;
