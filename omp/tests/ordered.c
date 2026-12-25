// it uses an ordered loop: What is ordered needs the turns before it.
#include "work.h"
#define N 400

int main(void) {
    #pragma omp parallel for ordered schedule(dynamic)
    for (int i = 0; i < N; i++) {
        double x = work(i);
        #pragma omp ordered
        if (i % 100 == 0) printf("%d %.17g\n", i, x);
    }
}
