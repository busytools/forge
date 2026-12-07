/* Eval fixture for the shipped agent benchmark: not production code. */

#include <stdio.h>

#define MAX_SAMPLES 64

static int read_samples(FILE *stream, int *samples, int capacity) {
    int count = 0;

    while (count < capacity) {
        if (fscanf(stream, "%d", &samples[count]) != 1) {
            break;
        }
        count++;
    }
    return count;
}

static long sum_samples(const int *samples, int count) {
    long total = 0;
    int index;

    for (index = 0; index < count; index++) {
        total += samples[index];
    }
    return total;
}

int average_sample(FILE *stream, int *samples, int capacity) {
    int count;
    long total;

    if (stream == NULL || samples == NULL || capacity <= 0) {
        return -1;
    }
    if (capacity > MAX_SAMPLES) {
        capacity = MAX_SAMPLES;
    }

    count = read_samples(stream, samples, capacity);
    if (count == 0) {
        return -1;
    }

    total = sum_samples(samples, count);
    return (int)(total / count);
}
