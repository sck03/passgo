#include <jni.h>
#include <stdlib.h>
#include "passgo.h"

JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_profile(JNIEnv *, jobject, jbyteArray, jbyteArray);
static jbyteArray result(JNIEnv *, const uint8_t *, intptr_t);
JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_protocolCatalog(JNIEnv *env, jobject self) {
    (void)self;
    uint8_t output[8192];
    return result(env,output,pg_protocol_catalog(output,sizeof(output)));
}
JNIEXPORT jint JNICALL Java_org_passgo_app_Native_controlKind(JNIEnv *env, jobject self, jbyteArray name) {
    (void)self;
    if (!name) return -1;
    jsize n=(*env)->GetArrayLength(env,name); if(n<1 || n>64)return -1;
    uint8_t input[64]; (*env)->GetByteArrayRegion(env,name,0,n,(jbyte*)input);
    if((*env)->ExceptionCheck(env))return -1;
    return (jint)pg_control_kind(input,(size_t)n);
}
JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_validateControl(JNIEnv *env, jobject self, jbyteArray request, jbyteArray reply) {
    (void)self;
    if(!request || !reply)return result(env,NULL,-1);
    jsize a=(*env)->GetArrayLength(env,request), b=(*env)->GetArrayLength(env,reply);
    if(a<1 || a>65536 || b<1 || b>65536)return result(env,NULL,-1);
    uint8_t input[65536], response[65536], message[256];
    (*env)->GetByteArrayRegion(env,request,0,a,(jbyte*)input);
    (*env)->GetByteArrayRegion(env,reply,0,b,(jbyte*)response);
    if((*env)->ExceptionCheck(env))return NULL;
    intptr_t n=pg_control_validate(input,(size_t)a,response,(size_t)b,message,sizeof(message));
    return result(env,message,n);
}

static jbyteArray result(JNIEnv *env, const uint8_t *data, intptr_t n) {
    if (n < 0) {
        jclass error = (*env)->FindClass(env, "java/lang/IllegalStateException");
        if (error) (*env)->ThrowNew(env, error, "Core operation failed");
        return NULL;
    }
    jbyteArray out = (*env)->NewByteArray(env, (jsize)n);
    if (out && n) (*env)->SetByteArrayRegion(env, out, 0, (jsize)n, (const jbyte *)data);
    return out;
}
JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_importProfile(JNIEnv *env, jobject self, jbyteArray path, jbyteArray data, jbyteArray revision, jbyteArray candidate) {
    (void)self;
    if (!path || !data || !revision || !candidate) return result(env,NULL,-1);
    jsize p=(*env)->GetArrayLength(env,path), n=(*env)->GetArrayLength(env,data), r=(*env)->GetArrayLength(env,revision), c=(*env)->GetArrayLength(env,candidate);
    if (p<1 || p>4096 || n<1 || n>1048576 || r>64 || c>64) return result(env,NULL,-1);
    uint8_t pbuf[4096], rbuf[64], cbuf[64], out[65536];
    (*env)->GetByteArrayRegion(env,path,0,p,(jbyte*)pbuf);
    (*env)->GetByteArrayRegion(env,revision,0,r,(jbyte*)rbuf);
    (*env)->GetByteArrayRegion(env,candidate,0,c,(jbyte*)cbuf);
    if ((*env)->ExceptionCheck(env)) return NULL;
    jbyte *bytes=(*env)->GetByteArrayElements(env,data,NULL);
    if (!bytes) return NULL;
    intptr_t size=pg_import_profile(pbuf,(size_t)p,(uint8_t*)bytes,(size_t)n,rbuf,(size_t)r,cbuf,(size_t)c,out,sizeof(out));
    (*env)->ReleaseByteArrayElements(env,data,bytes,JNI_ABORT);
    return result(env,out,size);
}
JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_fetchProfile(JNIEnv *env, jobject self, jbyteArray url) {
    (void)self;
    if (!url) return result(env,NULL,-1);
    jsize n=(*env)->GetArrayLength(env,url);
    if (n<1 || n>4096) return result(env,NULL,-1);
    uint8_t input[4096]; (*env)->GetByteArrayRegion(env,url,0,n,(jbyte*)input);
    if ((*env)->ExceptionCheck(env)) return NULL;
    uint8_t *output=malloc(1048576);
    if (!output) return result(env,NULL,-1);
    intptr_t size=pg_fetch_profile(input,(size_t)n,output,1048576);
    jbyteArray response=result(env,output,size); free(output); return response;
}
JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_decodeQr(JNIEnv *env, jobject self, jbyteArray data, jint width, jint height) {
    (void)self;
    if (!data || width<1 || height<1 || width>2048 || height>2048) return result(env,NULL,-1);
    jsize n=(*env)->GetArrayLength(env,data);
    if (n>1048576 || n!=width*height) return result(env,NULL,-1);
    jbyte *bytes=(*env)->GetByteArrayElements(env,data,NULL); if (!bytes) return NULL;
    uint8_t output[4096]; intptr_t size=pg_decode_qr((uint8_t*)bytes,(size_t)n,(size_t)width,(size_t)height,output,sizeof(output));
    (*env)->ReleaseByteArrayElements(env,data,bytes,JNI_ABORT);
    return result(env,output,size);
}
JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_profile(JNIEnv *env, jobject self, jbyteArray path, jbyteArray request) {
    (void)self;
    if (!path || !request) return result(env, NULL, -1);
    jsize plen=(*env)->GetArrayLength(env,path), len=(*env)->GetArrayLength(env,request);
    if (plen<1 || plen>4096 || len<1 || len>65536) return result(env,NULL,-1);
    uint8_t p[4096], input[65536], output[65536];
    (*env)->GetByteArrayRegion(env,path,0,plen,(jbyte *)p);
    (*env)->GetByteArrayRegion(env,request,0,len,(jbyte *)input);
    intptr_t n=pg_profile(p,(size_t)plen,input,(size_t)len,output,sizeof(output));
    return result(env,output,n);
}
JNIEXPORT jlong JNICALL Java_org_passgo_app_Native_start(JNIEnv *env, jobject self, jstring path, jbyteArray secrets) {
    (void)self;
    if (!path || !secrets) return -1;
    jsize n = (*env)->GetArrayLength(env, secrets);
    if (n > 16384) return -1;
    const char *p = (*env)->GetStringUTFChars(env, path, NULL);
    if (!p) return -1;
    jbyte *s = (*env)->GetByteArrayElements(env, secrets, NULL);
    jlong id = s ? pg_start((const uint8_t *)p, (size_t)(*env)->GetStringUTFLength(env, path), (const uint8_t *)s, (size_t)n) : -1;
    if (s) (*env)->ReleaseByteArrayElements(env, secrets, s, JNI_ABORT);
    (*env)->ReleaseStringUTFChars(env, path, p);
    return id;
}
JNIEXPORT jint JNICALL Java_org_passgo_app_Native_stop(JNIEnv *e, jobject s, jlong h) { (void)e; (void)s; return (jint)pg_stop((uint64_t)h); }
JNIEXPORT jint JNICALL Java_org_passgo_app_Native_networkChanged(JNIEnv *e, jobject s, jlong h) { (void)e; (void)s; return (jint)pg_network_changed((uint64_t)h); }
JNIEXPORT jint JNICALL Java_org_passgo_app_Native_memoryPressure(JNIEnv *e, jobject s, jlong h, jint level) { (void)e; (void)s; if(level<0 || level>2)return -1; return (jint)pg_memory_pressure((uint64_t)h,(uint8_t)level); }
JNIEXPORT jint JNICALL Java_org_passgo_app_Native_input(JNIEnv *env, jobject self, jlong h, jbyteArray data, jint len) {
    (void)self;
    if (!data || len < 1 || len > 9000 || len > (*env)->GetArrayLength(env, data)) return -1;
    uint8_t packet[9000];
    (*env)->GetByteArrayRegion(env, data, 0, len, (jbyte *)packet);
    return (jint)pg_input((uint64_t)h, packet, (size_t)len);
}
JNIEXPORT jint JNICALL Java_org_passgo_app_Native_inputBatch(JNIEnv *env, jobject self, jlong h, jbyteArray data, jint len) {
    (void)self;
    if (!data || len < 1 || len > 65536 || len > (*env)->GetArrayLength(env,data)) return -1;
    uint8_t packets[65536];
    (*env)->GetByteArrayRegion(env,data,0,len,(jbyte*)packets);
    if ((*env)->ExceptionCheck(env)) return -1;
    return (jint)pg_input_batch((uint64_t)h,packets,(size_t)len);
}
JNIEXPORT jint JNICALL Java_org_passgo_app_Native_outputBatch(JNIEnv *env, jobject self, jlong h, jbyteArray output) {
    (void)self;
    if (!output || (*env)->GetArrayLength(env,output) != 65536) return -1;
    uint8_t packets[65536];
    intptr_t n=pg_output_batch((uint64_t)h,packets,sizeof(packets));
    if (n>0) (*env)->SetByteArrayRegion(env,output,0,(jsize)n,(jbyte*)packets);
    return (*env)->ExceptionCheck(env) ? -1 : (jint)n;
}
JNIEXPORT jint JNICALL Java_org_passgo_app_Native_output(JNIEnv *env, jobject self, jlong h, jbyteArray output) {
    (void)self; uint8_t packet[9000];
    if (!output) return -1;
    jsize capacity = (*env)->GetArrayLength(env, output);
    if (capacity < 1 || capacity > 9000) return -1;
    intptr_t n = pg_output((uint64_t)h, packet, (size_t)capacity);
    if (n > 0) (*env)->SetByteArrayRegion(env, output, 0, (jsize)n, (const jbyte *)packet);
    return (*env)->ExceptionCheck(env) ? -1 : (jint)n;
}
JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_settings(JNIEnv *env, jobject self, jlong h) {
    (void)self; uint8_t data[65536];
    intptr_t n = pg_settings((uint64_t)h, data, sizeof(data));
    return result(env, data, n);
}
JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_command(JNIEnv *env, jobject self, jlong h, jbyteArray request) {
    (void)self;
    if (!request) return result(env, NULL, -1);
    jsize len = (*env)->GetArrayLength(env, request);
    if (len < 1 || len > 65536) return result(env, NULL, -1);
    uint8_t input[65536], output[65536];
    (*env)->GetByteArrayRegion(env, request, 0, len, (jbyte *)input);
    intptr_t n = pg_command((uint64_t)h, input, (size_t)len, output, sizeof(output));
    return result(env, output, n);
}
