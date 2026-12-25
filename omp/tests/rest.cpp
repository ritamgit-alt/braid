// alone: New regions, each right after one that the real library's threads ran. These are still going to rest then.
#include "work.h"
#define NEW 200
int mine, wrong, sum;
#pragma omp threadprivate(mine)

// Known to be short after the first time, and left to the library.
static void known() {
    #pragma omp parallel reduction(+ : wrong)
    wrong += mine != sum;
}

template <int I> static void each() {
    if constexpr (I > 0) {
        each<I - 1>();
        known();
        #pragma omp parallel
        mine += I;
        sum += I;
    }
}

int main() {
    each<NEW>();
    known();
    printf("%d %d\n", sum, wrong);
}
