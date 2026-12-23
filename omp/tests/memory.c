// split: Memory that the copies take and give back, also the program's.
#include "work.h"
#define N 600
typedef struct Node { struct Node *next; long value; char text[40]; } Node;

int main(void) {
    Node **lists = malloc(N * sizeof *lists);
    char **names = malloc(N * sizeof *names);
    for (int i = 0; i < N; i++) {
        lists[i] = NULL;
        names[i] = malloc(20 + i * 50);
        sprintf(names[i], "name %d", i);
    }
    for (int round = 0; round < 3; round++) {
        #pragma omp parallel for schedule(dynamic)
        for (int i = 0; i < N; i++) {
            char *much = calloc(1, 300000);
            much[i] = work(i) > 0;
            for (int k = 0; k < i % 9; k++) {
                Node *node = malloc(sizeof *node);
                node->next = lists[i];
                node->value = i * k + much[i];
                sprintf(node->text, "%d of %s", k, names[i]);
                lists[i] = node;
            }
            free(much);
            names[i] = realloc(names[i], 200 + 30 * round + i * 50);
            strcat(names[i], "+");
            if (i % 5 == round) {
                free(names[i]);
                names[i] = aligned_alloc(64, 64 * (i + 1));
                sprintf(names[i], "new %d %d", round, (int)((size_t)names[i] % 64));
            }
        }
        // The program goes on with what they left.
        lists = realloc(lists, (N + 100000 * round) * sizeof *lists);
        free(malloc(5000000));
    }
    unsigned long hash = 0;
    for (int i = 0; i < N; i++) {
        hash = mix(hash, names[i], strlen(names[i]));
        for (Node *node = lists[i], *next; node; node = next) {
            hash = mix(mix(hash, &node->value, 8), node->text, strlen(node->text));
            next = node->next;
            free(node);
        }
        free(names[i]);
    }
    printf("%lx\n", hash);
}
