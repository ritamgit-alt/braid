// split: One region around all sweeps, as programs that simulate something have it.
#include "work.h"
#define N 400
#define SWEEPS 3
double grids[2][N + 2];

int main(void) {
    double *from = grids[0], *to = grids[1], error = 0, all = 0;
    int sweeps = 0;
    for (int i = 0; i < N + 2; i++) from[i] = i % 17;
    #pragma omp parallel
    for (int sweep = 0; sweep < SWEEPS; sweep++) {
        #pragma omp for reduction(max : error)
        for (int i = 1; i <= N; i++) {
            to[i] = (from[i - 1] + from[i + 1]) / 2 + work(i) * 1e-9;
            error = fmax(error, fabs(to[i] - from[i]));
        }
        #pragma omp single
        {
            double *old = from;
            from = to, to = old;
            all += error, error = 0, sweeps++;
        }
    }
    printf("%d %.17g %lx\n", sweeps, all, mix(0, grids, sizeof grids));
}
