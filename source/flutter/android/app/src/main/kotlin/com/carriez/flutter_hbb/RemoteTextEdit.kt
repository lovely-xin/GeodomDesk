package com.carriez.flutter_hbb

// Accessibility offsets are UTF-16 positions. A stale range is safer at the
// end of the field than replacing the whole value when the cursor is unknown.
internal class RemoteTextEdit(val text: String, val start: Int, val end: Int) {
    fun replace(input: String): RemoteTextEdit {
        val edited = text.replaceRange(start, end, input)
        val cursor = start + input.length
        return RemoteTextEdit(edited, cursor, cursor)
    }

    companion object {
        fun read(value: CharSequence?, hint: Boolean, first: Int, last: Int): RemoteTextEdit {
            val text = if (hint) "" else value?.toString().orEmpty()
            if (first < 0 || last < 0) return RemoteTextEdit(text, text.length, text.length)
            fun insidePair(index: Int) = index in 1 until text.length &&
                text[index - 1].isHighSurrogate() && text[index].isLowSurrogate()
            var start = minOf(first, last, text.length)
            var end = maxOf(first, last).coerceAtMost(text.length)
            if (insidePair(start)) start += if (start == end) 1 else -1
            if (insidePair(end)) end++
            return RemoteTextEdit(text, start, end)
        }

        fun character(code: Int): String? {
            if (!Character.isValidCodePoint(code) || code in 0xD800..0xDFFF) return null
            return String(Character.toChars(code))
        }

        // Text commits are already one edit. Only physical key clicks need an up.
        fun needsUp(press: Boolean, text: String?) = press && text == null
    }
}
