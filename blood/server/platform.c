// Narrow macOS ABI for the system libraries. No application SQL lives here.
#include <CommonCrypto/CommonDigest.h>
#include <sqlite3.h>
#include <uuid/uuid.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <sys/stat.h>

static _Thread_local sqlite3 *db;
static _Thread_local int failed;
static _Thread_local unsigned char *output;
static _Thread_local size_t length;

static char *copystr(const void *p, size_t n) {
    if (n && memchr(p, 0, n)) return NULL;
    char *s = malloc(n+1);
    if (!s) return NULL;
    if (n) memcpy(s, p, n);
    s[n]=0;
    return s;
}
static void reset(void) {
    if (output) { memset_s(output, length, 0, length); free(output); }
    output = NULL;
    length = 0;
}
static int save(const void *p, size_t n) {
    reset();
    if (!n) return 1;
    if (!p || n > 32*1024*1024 || !(output=malloc(n))) return 0;
    memcpy(output,p,n);
    length=n;
    return 1;
}
uint64_t jv_size(void) { return length; }
void jv_take(void *dest, size_t n) {
    if (length && n==length) memcpy(dest,output,length);
    reset();
}
void jv_close(void) {
    if (db) sqlite3_close_v2(db);
    db=NULL;
    failed=0;
    reset();
}
int32_t jv_open(const char *p,size_t n) {
    jv_close();
    umask(0077);
    char *path=copystr(p,n);
    if (!path || !n) { free(path); return 0; }
    int rc=sqlite3_open_v2(path,&db,SQLITE_OPEN_READWRITE|SQLITE_OPEN_CREATE|SQLITE_OPEN_NOFOLLOW,NULL);
    free(path);
    if (rc!=SQLITE_OK) { jv_close(); return 0; }
    sqlite3_busy_timeout(db,3500);
    return sqlite3_exec(db,"PRAGMA trusted_schema=OFF;PRAGMA foreign_keys=ON;",NULL,NULL,NULL)==SQLITE_OK;
}
int32_t jv_script(const char *s,size_t n) {
    char *sql=copystr(s,n);
    if (!db || failed || !sql || sqlite3_exec(db,sql,NULL,NULL,NULL)!=SQLITE_OK) failed=1;
    free(sql);
    return !failed;
}
// One statement, positional TEXT bindings, scalar result (including SQLite JSON).
// A failed statement poisons this connection until close, including COMMIT.
void jv_query(const char *sql,size_t ns,const char *json,size_t nj) {
    sqlite3_stmt *q=NULL,*args=NULL;
    reset();
    if (!db || failed || ns>INT32_MAX || nj>INT32_MAX ||
        sqlite3_prepare_v2(db,sql,(int)ns,&q,NULL)!=SQLITE_OK || !q) goto bad;
    if (sqlite3_prepare_v2(db,"SELECT value FROM json_each(?)",-1,&args,NULL)!=SQLITE_OK ||
        sqlite3_bind_text(args,1,json,(int)nj,SQLITE_STATIC)!=SQLITE_OK) goto bad;
    int i=0, rc;
    while ((rc=sqlite3_step(args))==SQLITE_ROW) {
        const char *v=(const char*)sqlite3_column_text(args,0);
        if (!v || sqlite3_bind_text(q,++i,v,sqlite3_column_bytes(args,0),SQLITE_TRANSIENT)!=SQLITE_OK) goto bad;
    }
    if (rc!=SQLITE_DONE || i!=sqlite3_bind_parameter_count(q)) goto bad;
    rc=sqlite3_step(q);
    if (rc==SQLITE_ROW) {
        const void *v=sqlite3_column_blob(q,0);
        if (!save(v,sqlite3_column_bytes(q,0))) goto bad;
        rc=sqlite3_step(q);
    }
    if (rc!=SQLITE_DONE) goto bad;
    goto done;
bad:
    failed=1;
    reset();
done:
    sqlite3_finalize(args);
    sqlite3_finalize(q);
}
static void hex(const uint8_t *in,size_t n) {
    char out[64];
    const char *digits="0123456789abcdef";
    for(size_t i=0;i<n;i++) { out[2*i]=digits[in[i]>>4];out[2*i+1]=digits[in[i]&15]; }
    save(out,n*2);
}
void jv_digest(const void *in,size_t n) {
    uint8_t out[32];
    CC_SHA256(in,(CC_LONG)n,out);
    hex(out,32);
}
void jv_token(void) { uint8_t x[32]; arc4random_buf(x,sizeof(x)); hex(x,sizeof(x)); }
void jv_uuid(void) { uuid_t id; char s[37]; uuid_generate_random(id);uuid_unparse_lower(id,s);save(s,36); }
uint64_t jv_now(void) { return (uint64_t)time(NULL); }
