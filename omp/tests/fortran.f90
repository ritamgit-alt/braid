! split: Fortran. GCC compiles it for the same library, with a common block for each thread.
program waves
    use omp_lib
    implicit none
    integer, parameter :: n = 600
    integer :: i, k, calls
    real(8) :: x, total, largest, mine
    real(8), allocatable :: out(:)
    common /own/ calls
    !$omp threadprivate(/own/)

    allocate(out(n))
    total = 0
    largest = 0
    !$omp parallel private(x, k, mine)
    calls = 0
    mine = 0
    !$omp do reduction(+ : total)
    do i = 1, n
        x = i
        do k = 1, 150000
            x = sin(x) + i
        end do
        out(i) = x
        calls = calls + 1
        total = total + floor(1000 * x)
        mine = max(mine, x)
    end do
    !$omp critical
    largest = max(largest, mine)
    !$omp end critical
    !$omp end parallel
    k = 0
    !$omp parallel reduction(+ : k)
    k = k + calls
    !$omp end parallel
    print '(f20.3, 2f20.12, i8)', total, largest, sum(out), k
end program
