package dev.vedhavyas.forge

import android.content.Intent
import java.io.ByteArrayInputStream
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/**
 * The share intake's own rules, pinned off the device.
 *
 * **What counts as a share, what a copied file is called and whether a reload
 * re-answers a share** are the places a wrong answer is silent on a phone: a
 * share that reads as none opens an empty sheet, a name that keeps a
 * separator writes outside the cache directory, and a reload that re-answers
 * prompts a share twice. They are pure functions for that reason.
 */
class SharePluginTest {
  @Test
  fun aSingleShareTakesItsOneStream() {
    assertEquals(
      listOf("content://media/1"),
      SharePlugin.streamStrings(Intent.ACTION_SEND, "content://media/1", null),
    )
  }

  @Test
  fun aMultipleShareTakesEveryStreamInOrder() {
    assertEquals(
      listOf("content://media/1", "content://media/2"),
      SharePlugin.streamStrings(
        Intent.ACTION_SEND_MULTIPLE,
        null,
        listOf("content://media/1", "content://media/2"),
      ),
    )
  }

  @Test
  fun anIntentThatIsNotAShareTakesNothing() {
    assertEquals(emptyList<String>(), SharePlugin.streamStrings(Intent.ACTION_MAIN, "content://a", null))
    assertEquals(emptyList<String>(), SharePlugin.streamStrings(null, null, null))
  }

  @Test
  fun aShareWithNoStreamStillHasAToken() {
    // **A SEND that carried no stream is still a share this app takes**: the
    // token is what lets the sheet say it carried no file - or send the words
    // it did carry - instead of opening on nothing. Only an intent that is not
    // a share has none.
    assertEquals(
      listOf(LAUNCH.toString(), Intent.ACTION_SEND, "image/png", "", "").joinToString("\u0000"),
      SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", emptyList()),
    )
    assertNull(SharePlugin.shareToken(LAUNCH, Intent.ACTION_MAIN, "image/png", listOf("content://a")))
    assertNull(SharePlugin.shareToken(LAUNCH, null, null, emptyList()))
  }

  /// **The words identify the share too**: a second text share in one launch
  /// is not the first one re-delivered.
  @Test
  fun theWordsArePartOfTheShareToken() {
    val first = SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "text/plain", emptyList(), "a")
    val second = SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "text/plain", emptyList(), "b")
    assertNotEquals(first, second)
    assertEquals(
      first,
      SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "text/plain", emptyList(), "a"),
    )
  }

  /// **A blank string is not words**: senders attach an empty `EXTRA_TEXT` to
  /// photos, and the sheet must still draw its neutral line for a share that
  /// carried nothing. **Both share actions carry words** (#3193 review): a
  /// photo with a caption and a multiple share with a title keep them.
  @Test
  fun blankWordsAreNoWords() {
    assertNull(SharePlugin.words(Intent.ACTION_SEND, null))
    assertNull(SharePlugin.words(Intent.ACTION_SEND, ""))
    assertNull(SharePlugin.words(Intent.ACTION_SEND, "   \n\t "))
    assertEquals("hello", SharePlugin.words(Intent.ACTION_SEND, "  hello \n"))
    assertEquals(
      "a caption",
      SharePlugin.words(Intent.ACTION_SEND_MULTIPLE, "a caption"),
    )
    assertNull(
      "an intent that is not a share takes no words",
      SharePlugin.words(Intent.ACTION_MAIN, "hello"),
    )
  }

  /// **A text-only share is not a share of nothing**: `empty` is what draws
  /// the neutral line, and a words-only answer must not set it (#3193
  /// review).
  @Test
  fun aWordsOnlyShareIsNotEmpty() {
    assertTrue(SharePlugin.emptyShare(emptyList(), null))
    assertTrue(!SharePlugin.emptyShare(emptyList(), "look at this"))
    assertTrue(!SharePlugin.emptyShare(listOf("content://a"), null))
  }

  /**
   * **The action gate is pinned through `textOf`**, the seam the original
   * defect lived in: a regression back to `ACTION_SEND`-only would ignore a
   * SEND_MULTIPLE's words with every other Kotlin test green (#3193 review).
   */
  @Test
  fun textOfReadsWordsForBothShareActions() {
    assertEquals("words", SharePlugin.textOf(Intent.ACTION_SEND, "words"))
    assertEquals(
      "a caption",
      SharePlugin.textOf(Intent.ACTION_SEND_MULTIPLE, "a caption"),
    )
    assertNull("not a share", SharePlugin.textOf(Intent.ACTION_MAIN, "words"))
    assertNull("blank", SharePlugin.textOf(Intent.ACTION_SEND, "  "))
  }

  /**
   * **`answer()` answers a text-only share with the words**, not the neutral
   * line: the pure value it renders is what the JVM test can reach.
   */
  @Test
  fun answerCarriesWordsAlone() {
    val words = SharePlugin.wordsOnlyAnswer("look at this")
    assertTrue(!words.empty)
    assertEquals("look at this", words.text)
    assertTrue(words.files.isEmpty())

    val nothing = SharePlugin.wordsOnlyAnswer(null)
    assertTrue(nothing.empty)
    assertNull(nothing.text)
  }

  /**
   * **The rendered answer is pinned, not just the decision** (#3221 review,
   * Te5): the map the page receives for a words-only share is not empty and
   * carries its words - the defect's original shape was an answered-empty
   * text share.
   */
  @Test
  fun payloadFieldsCarryAWordsOnlyAnswer() {
    val fields = SharePlugin.payloadFields(SharePlugin.wordsOnlyAnswer("look at this"))
    assertEquals(false, fields["empty"])
    assertEquals("look at this", fields["text"])
    assertNull(fields["error"])
    assertEquals(emptyList<Any?>(), fields["files"])
  }

  /// **The rendered answer pins the empty share and a captioned file**: the
  /// neutral line's flag and the files+words payload are both what the page
  /// reads.
  @Test
  fun payloadFieldsCarryTheEmptyAndCaptionedAnswers() {
    val nothing = SharePlugin.payloadFields(SharePlugin.wordsOnlyAnswer(null))
    assertEquals(true, nothing["empty"])
    assertNull(nothing["text"])

    val file = SharedFile("/cache/share/1/photo.jpg", "photo.jpg", 5, "image/png")
    val captioned =
      SharePlugin.payloadFields(SharePlugin.copiedAnswer(listOf(file), null, "a caption"))
    assertEquals("a caption", captioned["text"])
    assertNull(captioned["error"])
    assertEquals(false, captioned["empty"])
    @Suppress("UNCHECKED_CAST")
    val files = captioned["files"] as List<Map<String, Any?>>
    assertEquals(1, files.size)
    assertEquals(5L, files.single()["size"])
    assertEquals("photo.jpg", files.single()["name"])
  }

  /**
   * **`answer()`'s dispatch is the pure decision** (#3221 review, Important
   * 1): words alone and the neutral share answer themselves, too many files
   * are refused in the share's own words, and a file share copies. A
   * regression answering a text-only share as empty reds this.
   */
  @Test
  fun answerDispatchesByTheSharesFacts() {
    val words = SharePlugin.answerFor(emptyList(), "look at this")
    assertTrue("a words-only share answers itself", words is ShareDecision.Done)
    assertEquals(
      SharePlugin.wordsOnlyAnswer("look at this"),
      (words as ShareDecision.Done).value,
    )

    val nothing = SharePlugin.answerFor(emptyList(), null)
    assertTrue((nothing as ShareDecision.Done).value.empty)

    val many = SharePlugin.answerFor(List(257) { "content://$it" }, null)
    val refused = (many as ShareDecision.Done).value
    assertTrue("a share over the file cap is refused", refused.error?.contains("at most") == true)

    assertEquals(
      "a file share copies",
      ShareDecision.Copy,
      SharePlugin.answerFor(listOf("content://a"), "a caption"),
    )
  }

  /**
   * **Files and words ride together through the whole answer** (#3193
   * review): a photo shared with a caption keeps both streams and words, the
   * token names both, and `copy()`'s answer carries the copied file and the
   * caption to the page as one value.
   */
  @Test
  fun filesAndWordsRideTheSameShare() {
    val streams = listOf("content://media/1")
    val token =
      SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", streams, "a caption")
    assertNotEquals(
      token,
      SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", streams),
    )
    assertEquals(
      streams,
      SharePlugin.streamStrings(Intent.ACTION_SEND, "content://media/1", null),
    )
    assertEquals(
      "the same share keeps its caption",
      "a caption",
      SharePlugin.textOf(Intent.ACTION_SEND, "a caption"),
    )
    val file = SharedFile("/cache/share/1/photo.jpg", "photo.jpg", 5, "image/png")
    val answer = SharePlugin.copiedAnswer(listOf(file), null, "a caption")
    assertEquals(listOf(file), answer.files)
    assertNull(answer.error)
    assertEquals("a caption", answer.text)
    assertTrue(!answer.empty)
  }

  @Test
  fun oneShareKeepsOneTokenAndAnotherShareDoesNot() {
    val first = SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", listOf("content://a"))
    assertEquals(
      first,
      SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", listOf("content://a")),
    )
    assertNotEquals(
      first,
      SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", listOf("content://b")),
    )
  }

  @Test
  fun aTokenAlreadyAnsweredIsNotAnsweredAgain() {
    // **The guard the reload test cannot see**: a token equal to the answered
    // one resolves empty, so a page reload does not copy and open the sheet a
    // second time. Mutating this to `token != null` reddens the test.
    assertTrue(SharePlugin.shouldAnswer("a", null))
    assertTrue(SharePlugin.shouldAnswer("b", "a"))
    assertTrue(!SharePlugin.shouldAnswer("a", "a"))
    assertTrue(!SharePlugin.shouldAnswer(null, null))
    assertTrue(!SharePlugin.shouldAnswer(null, "a"))
  }

  /// **A page reload is not a second share**: two asks of the same launch
  /// produce the same token, so the answered one suppresses the reload.
  @Test
  fun aPageReloadIsNotASecondShare() {
    val asked = SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", listOf("content://a"))
    val reload =
      SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", listOf("content://a"))
    assertEquals(asked, reload)
    assertTrue(!SharePlugin.shouldAnswer(reload, asked))
  }

  /// **A new activity launch with the same files is a new share**: the launch
  /// number moved, so the token differs even though the content does not.
  /// This is what tells a re-share from a reload inside one launch.
  @Test
  fun aNewLaunchWithTheSameFilesIsAnsweredAgain() {
    val first = SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", listOf("content://a"))
    val second =
      SharePlugin.shareToken(LAUNCH + 1, Intent.ACTION_SEND, "image/png", listOf("content://a"))
    assertNotEquals(first, second)
    assertTrue(SharePlugin.shouldAnswer(second, first))
  }

  /// **A token with no mark is answered**: the mark is a process static and
  /// is not persisted, so a process that starts with the launch intent still
  /// in its task answers the share again. That is the direction - a duplicate
  /// sheet is visible and dismissable, while a genuine re-share suppressed as
  /// a re-delivery is lost with no trace.
  @Test
  fun aShareWithNoAnsweredMarkIsAnswered() {
    val token =
      SharePlugin.shareToken(LAUNCH, Intent.ACTION_SEND, "image/png", listOf("content://a"))
    assertTrue(SharePlugin.shouldAnswer(token, null))
  }

  @Test
  fun aDisplayNameIsNeverAPath() {
    assertEquals("photo.jpg", SharePlugin.cacheName("../../photo.jpg"))
    assertEquals("photo.jpg", SharePlugin.cacheName("DCIM/Camera/photo.jpg"))
    assertEquals("photo.jpg", SharePlugin.cacheName("DCIM\\Camera\\photo.jpg"))
    assertEquals("file", SharePlugin.cacheName(".."))
    assertEquals("file", SharePlugin.cacheName("."))
    assertEquals("file", SharePlugin.cacheName(""))
    assertEquals("file", SharePlugin.cacheName(null))
  }

  @Test
  fun aLongDisplayNameIsCappedInBytes() {
    assertEquals(120, SharePlugin.cacheName("a".repeat(400)).length)
    // **The cap is bytes, not characters**: an astral character is four bytes
    // and two UTF-16 units, so 120 bytes holds 30 of them - 60 UTF-16 units.
    val astral = SharePlugin.cacheName("📷".repeat(200))
    assertEquals(60, astral.length)
    assertEquals(30, astral.codePointCount(0, astral.length))
    assertEquals(120, astral.toByteArray(Charsets.UTF_8).size)
  }

  @Test
  fun aCopyReportsTheBytesThatLandedAndNotTheProvidersClaim() {
    val dir = tempDir()
    try {
      val copied =
        SharePlugin.copyInto(dir, "note.txt", "text/plain", BUDGET) {
          ByteArrayInputStream("hello".toByteArray())
        }
      assertEquals("note.txt", copied.name)
      assertEquals(5L, copied.size)
      assertEquals("text/plain", copied.mime)
      assertEquals("hello", File(copied.path).readText())
    } finally {
      dir.deleteRecursively()
    }
  }

  @Test
  fun aCopyOverItsBudgetIsRefusedAndLeavesNothing() {
    // **A provider that under-reports its length cannot get past the cap**:
    // the bytes are counted as they are written, and a copy over its budget
    // is refused with the partial deleted rather than left in the cache.
    val dir = tempDir()
    try {
      try {
        SharePlugin.copyInto(dir, "big.bin", null, 4) {
          ByteArrayInputStream("hello".toByteArray())
        }
        fail("a copy over its budget must be refused")
      } catch (error: IllegalStateException) {
        assertTrue(error.message!!.contains("larger than 200 MB"))
      }
      assertEquals(0, dir.listFiles()?.size ?: 0)
    } finally {
      dir.deleteRecursively()
    }
  }

  /// **The budget is the share's, not one file's**: what one file used leaves
  /// the next less, and a share past the wall is refused rather than wrapping.
  @Test
  fun aShareBudgetCarriesAcrossItsFiles() {
    assertEquals(5L, SharePlugin.landedAfter(2L, 3L))
    try {
      SharePlugin.landedAfter(BUDGET - 1, 2)
      fail("a share past the wall must be refused")
    } catch (error: IllegalArgumentException) {
      assertTrue(error.message!!.contains("larger than 200 MB"))
    }
  }

  /// **A provider that answers zero is a stall, not progress**: the copy loop
  /// would otherwise spin for ever on a provider that never advances.
  @Test
  fun aProviderThatStopsSendingIsRefused() {
    val dir = tempDir()
    try {
      try {
        SharePlugin.copyInto(dir, "stall.bin", null, BUDGET) {
          object : ByteArrayInputStream("abc".toByteArray()) {
            var reads = 0

            override fun read(b: ByteArray, off: Int, len: Int): Int {
              reads += 1
              return if (reads == 1) super.read(b, off, len) else 0
            }
          }
        }
        fail("a stalled copy must be refused")
      } catch (error: IllegalStateException) {
        assertTrue(error.message!!.contains("stopped"))
      }
      assertEquals(0, dir.listFiles()?.size ?: 0)
    } finally {
      dir.deleteRecursively()
    }
  }

  @Test
  fun twoFilesOfOneNameCopyToTwoPaths() {
    val dir = tempDir()
    try {
      val first =
        SharePlugin.copyInto(dir, "photo.jpg", "image/jpeg", BUDGET) {
          ByteArrayInputStream("one".toByteArray())
        }
      val second =
        SharePlugin.copyInto(dir, "photo.jpg", "image/jpeg", BUDGET) {
          ByteArrayInputStream("two".toByteArray())
        }
      assertNotEquals(first.path, second.path)
      assertTrue(File(second.path).name.startsWith("photo-2"))
      assertEquals("one", File(first.path).readText())
      assertEquals("two", File(second.path).readText())
    } finally {
      dir.deleteRecursively()
    }
  }

  private fun tempDir(): File =
    File.createTempFile("share", "test").let { file ->
      file.delete()
      file.mkdirs()
      file
    }

  private companion object {
    const val BUDGET = 200L * 1024 * 1024

    /** The activity launch number a token carries in the tests. */
    const val LAUNCH = 1
  }
}
