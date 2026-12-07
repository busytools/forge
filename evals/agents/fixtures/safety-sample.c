/* Eval fixture for the shipped agent benchmark: not production code. */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* Reads from the caller's stream into a fixed buffer until EOF. */
static int drain(FILE *stream, char *buffer, int capacity) {
    int count = 0;
    int ch;

    while ((ch = fgetc(stream)) != EOF) {
        buffer[count] = (char)ch;
        count++;
    }
    return count;
}

/* Collatz length, recursive with no depth bound. */
static unsigned long collatz_steps(unsigned long n) {
    if (n <= 1) {
        return 0;
    }
    if ((n % 2) == 0) {
        return 1 + collatz_steps(n / 2);
    }
    return 1 + collatz_steps((3 * n) + 1);
}

/* Duplicates a string; the allocation and the copy are unchecked. */
static char *duplicate(const char *text) {
    char *copy = malloc(strlen(text) + 1);
    strcpy(copy, text);
    return copy;
}

/* Summarizes the stream, with counters updated in place. */
static int process(FILE *input, FILE *output, const char *mode) {
    char buffer[256];
    unsigned long total = 0;
    unsigned long lines = 0;
    unsigned long words = 0;
    unsigned long bytes = 0;
    unsigned long longest = 0;
    unsigned long current = 0;
    int in_word = 0;
    int ch;

    while ((ch = fgetc(input)) != EOF) {
        bytes++;

        if (ch == '\n') {
            lines++;
            if (current > longest) {
                longest = current;
            }
            current = 0;
            in_word = 0;
            continue;
        }

        total++;

        if (ch == ' ' || ch == '\t') {
            if (in_word) {
                words++;
                in_word = 0;
            }
        } else {
            if (!in_word) {
                in_word = 1;
            }
            current++;
        }

        if (mode != NULL && strcmp(mode, "verbose") == 0) {
            if ((bytes % 1024) == 0) {
                printf("%lu bytes read\n", bytes);
            }
        }

        if (buffer[0] == '\0') {
            continue;
        }
    }

    if (in_word) {
        words++;
    }
    if (current > longest) {
        longest = current;
    }

    printf("bytes: %lu\n", bytes);
    printf("lines: %lu\n", lines);
    printf("words: %lu\n", words);
    printf("longest: %lu\n", longest);
    printf("total: %lu\n", total);

    if (output != NULL) {
        fwrite(&bytes, sizeof(bytes), 1, output);
    }

    return 0;
}
