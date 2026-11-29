// Read a run of rows of an array column in one casacore call.
//
// rubbl_casatables reads one cell per call and builds new column objects
// each time, which costs a few microseconds per cell: for big Measurement
// Sets that, not the disk, is what limits reading speed. Reading a block of
// rows at once lets casacore copy whole tiles.

#include <casacore/tables/Tables.h>
#include <cstdint>
#include <cstring>
#include <exception>
#include <fcntl.h>
#include <unistd.h>

using namespace casacore;

static void set_err(char *err, size_t len, const char *msg) {
    if (len > 0) {
        strncpy(err, msg, len - 1);
        err[len - 1] = '\0';
    }
}

template <typename T>
static void read_rows(const Table &t, const char *col, const IPosition &shape, uint64_t row0, uint64_t nrow, void *out) {
    ArrayColumn<T> c(t, col);
    Array<T> a(shape, (T *)out, SHARE);
    c.getColumnRange(Slicer(IPosition(1, row0), IPosition(1, nrow)), a, False);
}

extern "C" {

void *rustyms_table_open(const char *path, char *err, size_t errlen) {
    try {
        return new Table(path, Table::Old);
    } catch (const std::exception &e) {
        set_err(err, errlen, e.what());
        return nullptr;
    }
}

void rustyms_table_close(void *t) { delete (Table *)t; }

// Read rows [row0, row0 + nrow) of column `col` into `out`, which holds
// `ndim` cell dimensions (`dims`, first fastest) times nrow elements of type
// `dtype`: 0 = Bool, 1 = Float, 2 = Double, 3 = Complex. All the rows' cells
// must have that shape. Returns 0 on success.
int rustyms_read_rows(void *t, const char *col, int dtype, const uint64_t *dims, int ndim, uint64_t row0,
                      uint64_t nrow, void *out, char *err, size_t errlen) {
    try {
        IPosition shape(ndim + 1);
        for (int i = 0; i < ndim; i++)
            shape[i] = dims[i];
        shape[ndim] = nrow;
        const Table &tab = *(Table *)t;
        switch (dtype) {
        case 0: read_rows<Bool>(tab, col, shape, row0, nrow, out); break;
        case 1: read_rows<Float>(tab, col, shape, row0, nrow, out); break;
        case 2: read_rows<Double>(tab, col, shape, row0, nrow, out); break;
        case 3: read_rows<Complex>(tab, col, shape, row0, nrow, out); break;
        default: set_err(err, errlen, "unknown data type"); return 1;
        }
        return 0;
    } catch (const std::exception &e) {
        set_err(err, errlen, e.what());
        return 1;
    }
}

// The sequence number of the data manager storing `col` (its files are
// table.f<seqnr>*), or -1.
int rustyms_column_seqnr(void *t, const char *col) {
    try {
        Record info = ((Table *)t)->dataManagerInfo();
        for (uInt i = 0; i < info.nfields(); i++) {
            const Record &dm = info.subRecord(i);
            Vector<String> cols = dm.asArrayString("COLUMNS");
            for (const String &c : cols)
                if (c == col)
                    return dm.asInt("SEQNR");
        }
    } catch (const std::exception &) {
    }
    return -1;
}

// Ask the kernel to start reading a file region into the page cache, so a
// later read doesn't wait on the disk. Does nothing where unsupported.
void rustyms_willneed(const char *path, uint64_t offset, uint64_t len) {
#ifdef POSIX_FADV_WILLNEED
    int fd = open(path, O_RDONLY);
    if (fd >= 0) {
        posix_fadvise(fd, (off_t)offset, (off_t)len, POSIX_FADV_WILLNEED);
        close(fd);
    }
#endif
}
}
