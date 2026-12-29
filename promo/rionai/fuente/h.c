#include <stdio.h>
#include <stdlib.h>
#include <windows.h>
#include <process.h>
#include "aero.c"
void orbyt_aero_yield(void){ SwitchToThread(); }
static double now(){ LARGE_INTEGER a,b; QueryPerformanceCounter(&a); QueryPerformanceFrequency(&b); return (double)a.QuadPart/b.QuadPart; }
typedef struct{Aero*a;int me;i64 seen;}W; static unsigned __stdcall th(void*p){W*w=p; aero_worker(w->a,w->me,w->seen); return 0;}
/* h modelo hilos max prompt salida.tsv ; {S}{E}{T}{U} = tokens especiales */
int main(int c,char**v){
 SetPriorityClass(GetCurrentProcess(),BELOW_NORMAL_PRIORITY_CLASS);
 HANDLE f=CreateFileA(v[1],GENERIC_READ,1,0,3,0,0); LARGE_INTEGER sz; GetFileSizeEx(f,&sz); HANDLE m=CreateFileMappingA(f,0,PAGE_READONLY,0,0,0); u8*g=MapViewOfFile(m,FILE_MAP_READ,0,0,0);
 int nt=atoi(v[2]), ngen=atoi(v[3]); i64 ctx=1024;
 i64 need=aero_open(g,sz.QuadPart,ctx,0,0); if(need<0)return 1; u8*ar=VirtualAlloc(0,need+64,MEM_COMMIT|MEM_RESERVE,PAGE_READWRITE); if(!ar){puts("sin memoria");return 1;}
 i64 h=aero_open(g,sz.QuadPart,ctx,ar,need); if(h<0&&h>-20)return 1; Aero*a=(Aero*)h; printf("arena %lld MB\n",need>>20);
 static i32 tk[4096]; int n=0; i64 seen=aero_team(a,nt); W w[16]; for(int i=1;i<nt;i++){w[i]=(W){a,i,seen}; _beginthreadex(0,0,th,&w[i],0,0);}
 static char q0[1<<15]; FILE*pf=fopen(v[4],"rb"); q0[fread(q0,1,sizeof q0-1,pf)]=0; char*q=q0;
 while(*q){ char*z=q; int id=0; while((z=strchr(z,'{'))){ if(z[1]&&z[2]=='}'){ if(z[1]=='S')id=a->im_start; else if(z[1]=='E')id=a->im_end; else if(z[1]=='T')id=151667; else if(z[1]=='U')id=151668; if(id)break;} z++; }
  size_t l=z?(size_t)(z-q):strlen(q); if(l)n+=aero_tokenize(a,(u8*)q,l,tk+n,4096-n); if(!z)break; tk[n++]=id; q=z+3; }
 double t0=now(); aero_eval(a,tk,n,0,1); double t1=now(); FILE*o=fopen(v[5],"wb"); int k=0; int p0=n;
 for(;k<ngen;k++){ if(!k)aero_ban(a,a->im_end); int r=n-p0<64?n-p0:64; i64 id=aero_sample(a,k?600:0,20,900,1050,tk+n-r,r,k?0:(u64)(now()*1e7)|1); if(id==a->im_end||id==a->eot)break;
  u8 b[256]; i64 L=aero_piece(a,id,b,256); fprintf(o,"%d %lld ",(int)((now()-t1)*1000),L); fwrite(b,1,L,o); fputc('\n',o); fflush(o); tk[n++]=(i32)id; aero_eval(a,&tk[n-1],1,n-1,1); }
 double t2=now(); printf("%s: %d leidos %.1fs, %d escritos %.1fs (%.1f/s)\n",v[5],p0,t1-t0,k,t2-t1,k/(t2-t1)); aero_stop(a); Sleep(50); return 0; }
