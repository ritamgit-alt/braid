// split: What copies print comes home. The order is as open as with threads.
#include "work.h"

int main(void) {
    printf("this is printed once\n");
    #pragma omp parallel for schedule(dynamic)
    for (int i = 0; i < 600; i++) {
        double x = work(i);
        printf("turn %d gave %g\n", i, x);
        if (i % 50 == 0) fprintf(stderr, "error output of turn %d\n", i);
    }
    printf("and this as well\n");
}
