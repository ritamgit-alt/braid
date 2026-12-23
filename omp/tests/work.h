// Shared by the test programs: work that takes its time, and a number that says what is in an array.
#include <math.h>
#include <omp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifndef TURNS
#define TURNS 150000 // about 3 ms
#endif

static double work(long i) {
    double x = i;
    for (int k = 0; k < TURNS; k++) x = sin(x) + i;
    return x;
}

static unsigned long mix(unsigned long hash, const void *at, size_t len) {
    const unsigned char *p = (const unsigned char *)at;
    for (size_t i = 0; i < len; i++) hash = (hash ^ p[i]) * 1099511628211u;
    return hash;
}
