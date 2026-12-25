// alone: Very many short loops in one region. Machines can't help there, and one thread at a time is no way either.
#include "work.h"
#define N 64
#define STEPS 4000
double out[N];

int main(void) {
    #pragma omp parallel
    for (int step = 0; step < STEPS; step++) {
        #pragma omp for
        for (int i = 0; i < N; i++)
            for (int k = 0; k < 500; k++) out[i] = sin(out[i]) + i;
    }
    printf("%lx\n", mix(0, out, sizeof out));
}
