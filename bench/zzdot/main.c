#include <stdio.h>
int main(void){enum{R=200,C=200};static double a[R*C],x[C],y[R];
for(int i=0;i<R*C;i++)a[i]=(i%13)*0.5-3.0; for(int i=0;i<C;i++)x[i]=1.0+i*0.01;
for(int t=3000;t>0;t--){for(int r=0;r<R;r++){double s=0;for(int j=0;j<C;j++)s+=a[r*C+j]*x[j];y[r]=s;}for(int r=0;r<R;r++)x[r]=y[r]*0.01+1.0;}
double s=0;for(int i=0;i<C;i++)s+=x[i];printf("%.17g\n",s);return 0;}
