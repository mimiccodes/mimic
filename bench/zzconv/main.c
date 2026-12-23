#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
static int64_t md(int64_t a, int64_t b){int64_t r=a%b; return r<0?r+b:r;}
static void gen(int64_t n,int64_t s,int64_t*o){for(int64_t i=0;i<n;i++)o[i]=md((i+s)*2654435761LL,199)-99;}
int main(){int64_t t=0;int64_t a[250],b[250],c[499];
for(int64_t r=3000;r>0;r--){gen(250,r,a);gen(250,r*7,b);
 for(int64_t k=0;k<499;k++){int64_t lo=k-249>0?k-249:0,hi=k<249?k:249,s=0;for(int64_t i=lo;i<=hi;i++)s+=a[i]*b[k-i];c[k]=s;}
 int64_t s=0;for(int k=0;k<499;k++)s+=c[k]; t+=s+c[r%499];}
printf("%lld\n",(long long)t);}
