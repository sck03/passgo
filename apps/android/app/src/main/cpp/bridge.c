#include <jni.h>
#include "passgo.h"

JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_profile(JNIEnv *, jobject, jbyteArray, jbyteArray);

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
JNIEXPORT jint JNICALL Java_org_passgo_app_Native_input(JNIEnv *env, jobject self, jlong h, jbyteArray data, jint len) {
    (void)self;
    if (!data || len < 1 || len > 9000 || len > (*env)->GetArrayLength(env, data)) return -1;
    uint8_t packet[9000];
    (*env)->GetByteArrayRegion(env, data, 0, len, (jbyte *)packet);
    return (jint)pg_input((uint64_t)h, packet, (size_t)len);
}
JNIEXPORT jbyteArray JNICALL Java_org_passgo_app_Native_output(JNIEnv *env, jobject self, jlong h) {
    (void)self; uint8_t packet[9000];
    intptr_t n = pg_output((uint64_t)h, packet, sizeof(packet));
    return result(env, packet, n);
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
