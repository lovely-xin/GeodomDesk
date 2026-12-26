package com.carriez.flutter_hbb

import org.junit.Assert.*
import org.junit.Test

class RemoteTextEditTest {
    private fun verify(edit: RemoteTextEdit, text: String, cursor: Int) {
        assertEquals(text, edit.text)
        assertEquals(cursor, edit.start)
        assertEquals(cursor, edit.end)
    }

    @Test fun replacesSelectedTextExactlyOnce() {
        for ((from, to) in listOf(1 to 3, 3 to 1)) {
            verify(RemoteTextEdit.read("甲乙丙丁", false, from, to).replace("中文🙂"), "甲中文🙂丁", 5)
        }
        assertFalse(RemoteTextEdit.needsUp(true, "中文"))
        assertFalse(RemoteTextEdit.needsUp(true, ""))
        assertFalse(RemoteTextEdit.needsUp(false, null))
        assertTrue(RemoteTextEdit.needsUp(true, null))
    }

    @Test fun unknownSelectionDoesNotWipeExistingText() {
        verify(RemoteTextEdit.read("甲乙", false, -1, -1).replace("丙"), "甲乙丙", 3)
        verify(RemoteTextEdit.read("甲乙", false, 1, Int.MAX_VALUE).replace("丙"), "甲丙", 2)
        verify(RemoteTextEdit.read("输入名称", true, 0, 4).replace("甲"), "甲", 1)
        verify(RemoteTextEdit.read(null, false, 1, 2).replace("甲"), "甲", 1)
    }

    @Test fun neverSplitsSupplementaryCharacters() {
        assertEquals("🙂", RemoteTextEdit.character(0x1F642))
        for (code in listOf(-1, 0xD800, 0xDFFF, 0x110000)) assertNull(RemoteTextEdit.character(code))
        verify(RemoteTextEdit.read("A🙂B", false, 2, 2).replace("C"), "A🙂CB", 4)
        verify(RemoteTextEdit.read("A🙂B", false, 2, 3).replace("C"), "ACB", 2)
        verify(RemoteTextEdit.read("A🙂B", false, 1, 2).replace("C"), "ACB", 2)
    }
}
