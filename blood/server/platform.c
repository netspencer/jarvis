// Narrow macOS ABI for the system libraries. No application SQL lives here.
#include <CommonCrypto/CommonDigest.h>
#include <sqlite3.h>
#include <uuid/uuid.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <unistd.h>
#include <pthread.h>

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

// Bounded, process-only byte cache. Expiry or eviction always gives a miss.
// Unlike a SQL column this never enters the household database or its backups.
typedef struct { char key[64]; char *data; size_t n; time_t expires; } Slot;
static Slot slots[16];
static pthread_mutex_t cache_lock = PTHREAD_MUTEX_INITIALIZER;
static void clear_slot(Slot *slot) {
    if (slot->data) {
        memset_s(slot->data,slot->n,0,slot->n);
        free(slot->data);
    }
    *slot=(Slot){0};
}
void jv_cache(const char *key,size_t k,const char *data,size_t n,uint32_t ttl) {
    reset();
    if (k!=64 || n>131072) return;
    pthread_mutex_lock(&cache_lock);
    time_t now=time(NULL);
    Slot *target=&slots[0];
    for (size_t i=0;i<sizeof(slots)/sizeof(slots[0]);i++) {
        Slot *s=&slots[i];
        if (s->data && s->expires<=now) clear_slot(s);
        if (s->data && !memcmp(key,s->key,k)) { target=s; break; }
        if (s->expires<target->expires) target=s;
    }
    if (!ttl) {
        if (target->data && !memcmp(key,target->key,k)) save(target->data,target->n);
    } else if (n || (target->data && !memcmp(key,target->key,k))) {
        clear_slot(target);
        if (n && (target->data=malloc(n))) {
            memcpy(target->key,key,k);
            memcpy(target->data,data,n);
            target->n=n;
            target->expires=now+ttl;
            save("1",1);
        }
    }
    pthread_mutex_unlock(&cache_lock);
}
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
int32_t jv_readonly(const char *p,size_t n) {
    jv_close();
    char *path=copystr(p,n);
    if (!path || !n) { free(path); return 0; }
    int rc=sqlite3_open_v2(path,&db,SQLITE_OPEN_READONLY|SQLITE_OPEN_NOFOLLOW,NULL);
    free(path);
    if (rc!=SQLITE_OK) { jv_close(); return 0; }
    return sqlite3_exec(db,"PRAGMA trusted_schema=OFF;",NULL,NULL,NULL)==SQLITE_OK;
}
int32_t jv_backup(const char *p,size_t n) {
    char *path=copystr(p,n);
    if (!path || !db || failed || !n) { free(path); return 0; }
    int fd=open(path,O_CREAT|O_EXCL|O_WRONLY|O_NOFOLLOW,0600);
    if (fd<0) { free(path); return 0; }
    close(fd);
    sqlite3 *target=NULL;
    int ok=0;
    if (sqlite3_open_v2(path,&target,SQLITE_OPEN_READWRITE|SQLITE_OPEN_NOFOLLOW,NULL)==SQLITE_OK) {
        sqlite3_backup *b=sqlite3_backup_init(target,"main",db,"main");
        if (b) {
            int rc=sqlite3_backup_step(b,-1);
            ok=sqlite3_backup_finish(b)==SQLITE_OK && rc==SQLITE_DONE;
            // A portable backup must open read-only without WAL sidecars.
            if (ok) ok=sqlite3_exec(target,"PRAGMA journal_mode=DELETE",NULL,NULL,NULL)==SQLITE_OK;
        }
    }
    if (target) sqlite3_close(target);
    if (!ok) unlink(path);
    free(path);
    return ok;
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

#include <curl/curl.h>
#include <Security/Security.h>
#include <unistd.h>
#include <lzma.h>
#include <zstd.h>
#include <openssl/evp.h>
#include <openssl/kdf.h>
#include <openssl/rsa.h>
#include <openssl/x509.h>

void jv_sleep(uint32_t n) {
    struct timespec t = {n/1000,(n%1000)*1000000L};
    nanosleep(&t,NULL);
}
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
void jv_md5(const void *p,size_t n) {
    uint8_t digest[16];
    CC_MD5(p,(CC_LONG)n,digest);
    hex(digest,16);
}
int32_t jv_account(void) {
    reset();
    const char service[]="Jarvis Ecovacs";
    void *p=NULL; UInt32 n=0;
    OSStatus rc=SecKeychainFindGenericPassword(NULL,sizeof(service)-1,service,2,"US",&n,&p,NULL);
    if (rc==errSecSuccess) {
        save(p,n);
        SecKeychainItemFreeContent(NULL,p);
    }
    return rc;
}
int32_t jv_save_account(const char *data,size_t n) {
    const char service[]="Jarvis Ecovacs";
    SecKeychainItemRef item=NULL;
    OSStatus rc=SecKeychainFindGenericPassword(NULL,sizeof(service)-1,service,2,"US",NULL,NULL,&item);
    if (rc==errSecItemNotFound && n)
        return SecKeychainAddGenericPassword(NULL,sizeof(service)-1,service,2,"US",(UInt32)n,data,NULL);
    if (rc!=errSecSuccess) return rc;
    rc=n ? SecKeychainItemModifyAttributesAndData(item,NULL,(UInt32)n,data) : SecKeychainItemDelete(item);
    CFRelease(item);
    return rc;
}
#pragma clang diagnostic pop

void jv_prompt(uint32_t which) {
    reset();
    const char *cmd[]={
        "/usr/bin/osascript -e 'text returned of (display dialog \"Ecovacs US email\" with title \"Jarvis\" default answer \"\")'",
        "/usr/bin/osascript -e 'text returned of (display dialog \"Ecovacs password\" with title \"Jarvis\" default answer \"\" with hidden answer)'",
        "/usr/bin/osascript -e 'text returned of (display dialog \"Ecovacs verification code\" with title \"Jarvis\" default answer \"\" with hidden answer)'"
    };
    if (which>=3) return;
    FILE *p=popen(cmd[which],"r");
    if (!p) return;
    char value[1024]={0};
    size_t n=fread(value,1,sizeof value,p);
    if (pclose(p)==0 && n && n<sizeof value && value[n-1]=='\n') save(value,n-1);
    memset_s(value,sizeof value,0,sizeof value);
}

// OpenSSL EVP bindings for the vendor's two public-key envelope formats.
void jv_seal(const unsigned char *der,size_t n,const unsigned char *msg,size_t len) {
    reset();
    if (!n || n>8192 || !len || len>1024) return;
    EVP_PKEY *pub=d2i_PUBKEY(NULL,&der,(long)n), *ephemeral=NULL;
    EVP_PKEY_CTX *ctx=NULL,*kdf=NULL;
    EVP_CIPHER_CTX *aes=NULL;
    unsigned char out[2048],shared[32],key[32];
    size_t size=sizeof out, sk=sizeof shared, kl=sizeof key, point=65;
    int written=0,tail=0;
    if (!pub) return;
    if (EVP_PKEY_is_a(pub,"RSA")) {
        ctx=EVP_PKEY_CTX_new(pub,NULL);
        if (ctx && EVP_PKEY_encrypt_init(ctx)>0 && EVP_PKEY_CTX_set_rsa_padding(ctx,RSA_PKCS1_PADDING)>0 &&
            EVP_PKEY_encrypt(ctx,out,&size,msg,len)>0) save(out,size);
        goto done;
    }
    if (!EVP_PKEY_is_a(pub,"EC")) goto done;
    ephemeral=EVP_PKEY_Q_keygen(NULL,NULL,"EC","prime256v1");
    if (!ephemeral || EVP_PKEY_get_octet_string_param(ephemeral,"pub",out,65,&point)!=1 || point!=65) goto done;
    ctx=EVP_PKEY_CTX_new(ephemeral,NULL);
    if (!ctx || EVP_PKEY_derive_init(ctx)<=0 || EVP_PKEY_derive_set_peer(ctx,pub)<=0 ||
        EVP_PKEY_derive(ctx,shared,&sk)<=0 || sk!=sizeof shared) goto done;
    kdf=EVP_PKEY_CTX_new_id(EVP_PKEY_HKDF,NULL);
    if (!kdf || EVP_PKEY_derive_init(kdf)<=0 || EVP_PKEY_CTX_set_hkdf_md(kdf,EVP_sha256())<=0 ||
        EVP_PKEY_CTX_set1_hkdf_key(kdf,shared,(int)sk)<=0 || EVP_PKEY_CTX_add1_hkdf_info(kdf,out,65)<=0 ||
        EVP_PKEY_derive(kdf,key,&kl)<=0 || kl!=sizeof key) goto done;
    arc4random_buf(out+65,12);
    aes=EVP_CIPHER_CTX_new();
    if (aes && EVP_EncryptInit_ex(aes,EVP_aes_256_gcm(),NULL,key,out+65)==1 &&
        EVP_EncryptUpdate(aes,out+77,&written,msg,(int)len)==1 &&
        EVP_EncryptFinal_ex(aes,out+77+written,&tail)==1 &&
        EVP_CIPHER_CTX_ctrl(aes,EVP_CTRL_GCM_GET_TAG,16,out+77+written+tail)==1)
        save(out,77+written+tail+16);
done:
    OPENSSL_cleanse(shared,sizeof shared);
    OPENSSL_cleanse(key,sizeof key);
    EVP_CIPHER_CTX_free(aes);
    EVP_PKEY_CTX_free(kdf);
    EVP_PKEY_CTX_free(ctx);
    EVP_PKEY_free(ephemeral);
    EVP_PKEY_free(pub);
}

void jv_escape(const char *p,size_t n) {
    reset();
    if (!n || n>INT32_MAX) return;
    char *s=curl_easy_escape(NULL,p,(int)n);
    if (s) { save(s,strlen(s)); curl_free(s); }
}
static size_t append_body(char *ptr,size_t size,size_t nmemb,void *ignore) {
    size_t n=size*nmemb;
    if (!n || n>16*1024*1024-length) return 0;
    unsigned char *buf=realloc(output,length+n);
    if (!buf) return 0;
    output=buf;
    memcpy(output+length,ptr,n);
    length+=n;
    return n;
}
int32_t jv_fetch(const char *u,size_t nu,const char *h,size_t nh,const void *body,size_t nb) {
    reset();
    CURL *c=curl_easy_init();
    long status=0;
    char *url=copystr(u,nu),*headers=copystr(h,nh);
    struct curl_slist *list=NULL;
    if (!url || !headers || !c) goto done;
    char *rest=headers,*line;
    while ((line=strsep(&rest,"\n"))) {
        if (!*line) continue;
        if (strchr(line,'\r')) goto done;
        struct curl_slist *next=curl_slist_append(list,line);
        if (!next) goto done;
        list=next;
    }
    curl_easy_setopt(c,CURLOPT_URL,url);
    // A loopback bearer credential must never be sent to a configured HTTP proxy.
    curl_easy_setopt(c,CURLOPT_NOPROXY,"127.0.0.1,localhost");
    curl_easy_setopt(c,CURLOPT_HTTPHEADER,list);
    curl_easy_setopt(c,CURLOPT_CONNECTTIMEOUT_MS,5000L);
    curl_easy_setopt(c,CURLOPT_TIMEOUT_MS,strncmp(url,"http://127.0.0.1:",17)==0 ? 3500L : 25000L);
    curl_easy_setopt(c,CURLOPT_NOSIGNAL,1L);
    curl_easy_setopt(c,CURLOPT_WRITEFUNCTION,append_body);
    if (nb) {
        curl_easy_setopt(c,CURLOPT_POSTFIELDSIZE,(long)nb);
        curl_easy_setopt(c,CURLOPT_POSTFIELDS,body);
    }
    if (curl_easy_perform(c)==CURLE_OK) curl_easy_getinfo(c,CURLINFO_RESPONSE_CODE,&status);
done:
    curl_slist_free_all(list);
    if (c) curl_easy_cleanup(c);
    free(url); free(headers);
    if (status<200 || status>=300) reset();
    return (int32_t)status;
}

void jv_inflate(const uint8_t *p,size_t n,_Bool zstd) {
    reset();
    const size_t cap=8*1024*1024;
    if (!n || n>cap) return;
    uint8_t *out=malloc(cap);
    if (!out) return;
    if (zstd) {
        size_t len=ZSTD_decompress(out,cap,p,n);
        if (!ZSTD_isError(len)) save(out,len);
    } else {
        lzma_stream st=LZMA_STREAM_INIT;
        if (lzma_alone_decoder(&st,64*1024*1024)==LZMA_OK) {
            st.next_in=p; st.avail_in=n; st.next_out=out; st.avail_out=cap;
            if (lzma_code(&st,LZMA_FINISH)==LZMA_STREAM_END) save(out,cap-st.avail_out);
            lzma_end(&st);
        }
    }
    free(out);
}
