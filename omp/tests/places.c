// split: Every place where a thread can write: the heap, global variables, and the stack of whoever waits.
#include "work.h"
#define N 600
double table[N];            // begins as zeros
char letters[N] = "some of it is there from the start";
static unsigned char bytes[N * 3];

int main(void) {
    double local[N], *heap = malloc(N * sizeof *heap), *large = calloc(1 << 20, sizeof *large);
    memset(local, 0, sizeof local);
    long down = 0;
    #pragma omp parallel for schedule(dynamic)
    for (long i = 0; i < N; i++) {
        double x = work(i);
        heap[i] = x;
        table[i] = x + 1;
        local[i] = x + 2;
        letters[i] = 'a' + i % 26;
        // Neighbours in one word, which are often from two copies.
        for (int k = 0; k < 3; k++) bytes[3 * i + k] = i * k;
        large[i * 1700] = x;
    }
    // Backwards, in steps, to a number below zero.
    #pragma omp parallel for schedule(dynamic, 3)
    for (int i = 900; i > -900; i -= 4) large[i + 900] = work(i);
    for (long i = 0; i < 1 << 20; i++) down += large[i] != 0;
    unsigned long hash = mix(mix(mix(0, heap, N * sizeof *heap), table, sizeof table), local, sizeof local);
    hash = mix(mix(mix(hash, letters, N), bytes, sizeof bytes), large, 8 << 20);
    printf("%lx %ld\n", hash, down);
}
