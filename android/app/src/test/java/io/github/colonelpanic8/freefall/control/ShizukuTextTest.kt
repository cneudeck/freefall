package io.github.colonelpanic8.freefall.control

import io.github.colonelpanic8.freefall.control.ShizukuPrimitives.Failure
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class ShizukuTextTest {
    @Test
    fun `mappable text uses only key events`() {
        val sent = mutableListOf<Int>()
        ShizukuPrimitives.input(
            "abc + %",
            clear = false,
            keyEvents = {
                assertEquals("abc + %", it)
                arrayOf(1, 2, 3)
            },
            injectKey = sent::add,
            editFocusedText = { _, _ -> error("unexpected field access") },
        )
        assertEquals(listOf(1, 2, 3), sent)
    }

    @Test
    fun `Chinese emoji and mixed input use one whole edit on either display`() {
        for (display in listOf(0, 42)) {
            for (input in listOf("你好世界", "😀", "hello 世界🌏!")) {
                val field = FocusedTextField(display, "Search", -1, -1, showingHint = true)
                val writes = mutableListOf<String>()
                ShizukuPrimitives.input<Int>(
                    input,
                    clear = false,
                    keyEvents = {
                        assertEquals(input, it)
                        null
                    },
                    injectKey = { error("unexpected key") },
                    editFocusedText = { text, clear ->
                        assertFalse(clear)
                        field.edit(display, text, clear, writes::add) { error("unnecessary selection") }
                    },
                )
                assertEquals(listOf(input), writes)
            }
        }
    }

    @Test
    fun `clear bypasses key mapping and replaces the whole value on either display`() {
        for (display in listOf(0, 42)) {
            val field = FocusedTextField(display, "abc", 1, 2)
            val writes = mutableListOf<String>()
            for (input in listOf("new", "新", "")) {
                ShizukuPrimitives.input<Int>(
                    input,
                    clear = true,
                    keyEvents = { error("unexpected mapping") },
                    injectKey = { error("unexpected key") },
                    editFocusedText = { text, clear ->
                        field.edit(display, text, clear, writes::add) { error("unnecessary selection") }
                    },
                )
            }
            assertEquals(listOf("new", "新", ""), writes)
        }
    }

    @Test
    fun `insertion preserves both sides and places cursor after inserted UTF-16 units`() {
        assertEdit(FocusedTextField(0, null, 0, 0), "你好", "你好")
        assertEdit(FocusedTextField(0, "abc", 3, 3), "你", "abc你")
        assertEdit(FocusedTextField(0, "abc", 0, 0), "你", "你abc", 1)
        assertEdit(FocusedTextField(0, "🐾abc", 2, 2), "中🌏", "🐾中🌏abc", 5)
        assertEdit(FocusedTextField(0, "a🌏b", 1, 3), "中", "a中b", 2)
        assertEdit(FocusedTextField(0, "a🌏b", 3, 1), "中", "a中b", 2)
        assertEdit(FocusedTextField(0, "abc", 1, 3), "🙂", "a🙂")
    }

    @Test
    fun `wrong display password and unsafe selections fail before writing`() {
        for (field in listOf(
            FocusedTextField(42, "", 0, 0),
            FocusedTextField(0, "••", 2, 2, password = true),
            FocusedTextField(0, null, -1, -1),
            FocusedTextField(0, "abc", -1, -1),
            FocusedTextField(0, "abc", -1, 2),
            FocusedTextField(0, "abc", 0, 4),
            FocusedTextField(0, "a🌏b", 2, 3),
        )) {
            val failure =
                assertThrows(Failure::class.java) {
                    field.edit(0, "中", false, { error("unexpected write") }, { error("unexpected cursor change") })
                }
            assertFalse(failure.dispatched)
            assertFalse(canRetryCommandAfterReconnect(failure))
        }
        val main = FocusedTextField(0, "abc", 1, 1)
        val failure = assertThrows(Failure::class.java) { main.edit(42, "中", true, { true }, { true }) }
        assertFalse(failure.dispatched)
    }

    @Test
    fun `failed or uncertain text and cursor actions are never replayed`() {
        val field = FocusedTextField(42, "ab", 1, 1)
        for (failAtCursor in listOf(false, true)) {
            for (throws in listOf(false, true)) {
                val actions = mutableListOf<String>()

                fun fail(): Boolean = if (throws) error("disconnected") else false

                val failure =
                    assertThrows(Failure::class.java) {
                        field.edit(
                            42,
                            "中",
                            false,
                            setText = {
                                actions.add(it)
                                failAtCursor || fail()
                            },
                            setCursor = {
                                actions.add("cursor $it")
                                fail()
                            },
                        )
                    }
                assertEquals(if (failAtCursor) listOf("a中b", "cursor 2") else listOf("a中b"), actions)
                assertTrue(failure.dispatched)
                assertFalse(canRetryCommandAfterReconnect(failure))
            }
        }
    }

    @Test
    fun `uncertain first key or rejected later key does not replay via either path`() {
        for (throws in listOf(false, true)) {
            val failure =
                assertThrows(Failure::class.java) {
                    ShizukuPrimitives.input(
                        "ab",
                        clear = false,
                        keyEvents = { arrayOf(1, 2) },
                        injectKey = { if (throws) error("disconnected") else it == 1 },
                        editFocusedText = { _, _ -> error("unexpected field access") },
                    )
                }
            assertTrue(failure.dispatched)
            assertFalse(canRetryCommandAfterReconnect(failure))
        }
    }

    private fun assertEdit(
        field: FocusedTextField,
        input: String,
        expected: String,
        cursor: Int? = null,
    ) {
        val writes = mutableListOf<String>()
        val moves = mutableListOf<Int>()
        field.edit(0, input, false, writes::add, moves::add)
        assertEquals(listOf(expected), writes)
        assertEquals(listOfNotNull(cursor), moves)
    }
}
