// split: Sums of loops that the compiler shares out. Every thread adds its part with one instruction at the end.
#include "work.h"
#define N 600
long hits[16];
double total;

int main(void) {
    double sum = 0, best = -1e9;
    long product = 1;
    #pragma omp parallel for reduction(+ : sum)
    for (int i = 0; i < N; i++) sum += floor(1000 * work(i));
    #pragma omp parallel for reduction(+ : hits, total) reduction(max : best) reduction(* : product)
    for (int i = 0; i < N; i++) {
        double x = work(i);
        hits[i % 16] += i;
        total += floor(1000 * x);
        if (x > best) best = x;
        if (i % 100 == 7) product *= 3;
    }
    printf("%.17g %.17g %.17g %ld %lx\n", sum, total, best, product, mix(0, hits, sizeof hits));
}
