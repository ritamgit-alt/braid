// it uses a critical section: Seen while the loop is tried, before anything is split.
#include "work.h"
#define N 600

int main(void) {
    double best = 0;
    #pragma omp parallel for schedule(dynamic)
    for (int i = 0; i < N; i++) {
        double x = work(i);
        #pragma omp critical
        if (x > best) best = x;
    }
    printf("%.17g\n", best);
}
