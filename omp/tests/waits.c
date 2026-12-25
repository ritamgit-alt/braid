// only one can do at a time: A critical section in every turn of a loop that the compiler shares out.
#include "work.h"
#define N 600

int main(void) {
    double best = 0;
    #pragma omp parallel for
    for (int i = 0; i < N; i++) {
        double x = work(i);
        #pragma omp critical
        best = fmax(best, x);
    }
    printf("%.17g\n", best);
}
