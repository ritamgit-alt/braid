// split: What GCC does with atomic instructions after the loop, where no library sees them.
#include "work.h"
#define N 600
long hits[16];

int main(void) {
    long count = 5, product = 1;
    double best = -1e9;
    #pragma omp parallel for schedule(dynamic, 2) reduction(+ : count)
    for (int i = 0; i < N; i++) count += work(i) > i;
    #pragma omp parallel for schedule(guided) reduction(+ : count, hits) reduction(max : best) reduction(* : product)
    for (int i = 0; i < N; i++) {
        double x = work(i);
        count += i;
        hits[i % 16] += i;
        if (x > best) best = x;
        if (i % 100 == 7) product *= 3;
    }
    // In whole numbers, so that the order of adding them up does not show.
    double sum = 0;
    #pragma omp parallel for schedule(dynamic) reduction(+ : sum)
    for (int i = 0; i < N; i++) sum += floor(1000 * work(i));
    printf("%ld %.17g %ld %.17g %lx\n", count, best, product, sum, mix(0, hits, sizeof hits));
}
