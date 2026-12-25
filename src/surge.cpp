#include <cstdio>
#include <vector>
#include <cstring>
#include <cstdint>
#include <dlfcn.h>
#include <algorithm>
#include <cstdlib>
#include <unistd.h>
using namespace std;
struct V{uint32_t a,b,c;};
struct Entry { V v; bool(*init)(const char*);void (*deinit)();const void*(*factory)(const char*);};
struct Host{V v; void* data;const char *name,*vend,*url,*ver; const void*(*ext)(const Host*,const char*); void (*restart)(const Host*),(*proc)(const Host*),(*cb)(const Host*);};
struct Desc{V v;const char *id,*name;};
struct Plug;
struct Factory{uint32_t (*count)(const Factory*);const Desc*(*desc)(const Factory*,uint32_t);const Plug*(*create)(const Factory*,const Host*,const char*);};
struct Buf{float** data;double** d;uint32_t nc,lat;uint64_t mask;};
struct Header{uint32_t size,time;uint16_t space,type;uint32_t flags;};
struct Note{Header h;int32_t nid;int16_t port,chan,key;double vel;};
struct In{void *ctx;uint32_t (*size)(const In*);const Header* (*get)(const In*,uint32_t);};
struct Out{void *ctx;bool (*push)(const Out*,const Header*);};
struct Transport{Header h;uint32_t flags; int64_t beats,seconds; double tempo,inc;int64_t b1,b2,s1,s2,bar;int32_t barno;uint16_t num,den;};
struct Process{int64_t t;uint32_t n; const Transport *tr;const Buf *ins;Buf *outs;uint32_t ni,no;const In*in;const Out*out;};
struct Plug{const Desc*d;void*p;bool(*init)(const Plug*);void(*destroy)(const Plug*);bool(*act)(const Plug*,double,uint32_t,uint32_t);void(*deact)(const Plug*);bool(*start)(const Plug*);void(*stop)(const Plug*);void(*reset)(const Plug*);int32_t(*process)(const Plug*,const Process*);const void*(*ext)(const Plug*,const char*);void(*main)(const Plug*);};
struct Stream{FILE*f;int64_t(*io)(const Stream*,void*,uint64_t);};
struct State{bool(*save)(const Plug*,const Stream*);bool(*load)(const Plug*,const Stream*);};
void noop(const Host*){}
vector<Note> events;
// Offline helper for the Surge XT CLAP bundle. stdin = start, length (frames),
// key, velocity. Main stereo bus only. Run a fresh process for each patch.
#include <cmath>
#include <string>
static int fail(const char* msg) { fprintf(stderr,"%s\n",msg);return 1; }
int main(int argc,char**argv){
 if(argc!=5) return fail("Expected bundle, FXP, frames and BPM");
 const int N=64,rate=48000,frames=atoi(argv[3]);
 const double tempo=atof(argv[4]);
 if(frames<=0 || frames>rate*3600 || !isfinite(tempo) || tempo<=0) return 1;
 auto dl=dlopen((string(argv[1])+"/Contents/MacOS/Surge XT").c_str(),RTLD_NOW|RTLD_LOCAL);
 if(!dl)return fail(dlerror());
 auto e=(const Entry*)dlsym(dl,"clap_entry");
 if(!e||!e->init(argv[1]))return fail("CLAP entry");
 auto f=(const Factory*)e->factory("clap.plugin-factory");
 if(!f || !f->count(f))return fail("No CLAP instrument");
 auto d=f->desc(f,0);
 if(!d || strcmp(d->id,"org.surge-synth-team.surge-xt"))return fail("Expected Surge XT");
 Host host{{1,2,0},nullptr,"StemDesk","Local","https://localhost","1",
   [](const Host*,const char*)->const void*{return nullptr;},noop,noop,noop};
 auto p=f->create(f,&host,d->id);
 if(!p||!p->init(p))return fail("Plugin init");
 auto st=(const State*)p->ext(p,"clap.state");
 FILE*file=fopen(argv[2],"rb");
 if(!st || !file || fseek(file,60,SEEK_SET))return fail("Patch read");
 Stream stream{file,[](const Stream*s,void*b,uint64_t n)->int64_t{return fread(b,1,n,s->f);}};
 if(!st->load(p,&stream))return fail("Surge rejected patch");
 fclose(file);
 vector<Note> list;
 int key,start,len;double vel;
 while(scanf("%d %d %d %lf",&start,&len,&key,&vel)==4){
  if(start<0||len<1||key<0||key>127||!(vel>0&&vel<=1))return fail("Invalid note");
  for(int off:{0,1})list.push_back({{sizeof(Note),uint32_t(start+len*off),0,uint16_t(off),0},-1,0,0,(int16_t)key,vel});
 }
 sort(list.begin(),list.end(),[](const Note&a,const Note&b){
   if(a.h.time==b.h.time)return a.h.type>b.h.type;
   return a.h.time<b.h.time;
 });
 if(!p->act(p,rate,N,N)||!p->start(p))return fail("Activate");
 In in{nullptr,[](const In*)->uint32_t{return events.size();},[](const In*,uint32_t i) -> const Header* {return &events[i].h;}};
 Out out{nullptr,[](const Out*,const Header*){return true;}};
 float a[8][N]={},*ptr[8]; for(int i=0;i<8;i++)ptr[i]=a[i];
 Buf ins{ptr,nullptr,2,0,0},outs[3]={{ptr+2,nullptr,2,0,0},{ptr+4,nullptr,2,0,0},{ptr+6,nullptr,2,0,0}};
 Transport tr{{sizeof(Transport),0,0,9,0},31,0,0,tempo,0,0,0,0,0,0,0,4,4};
 size_t next=0;
 for(int i=0;i<frames;i+=N){
  events.clear();
  while(next<list.size() && list[next].h.time<uint32_t(i+N)){
   auto n=list[next++];n.h.time-=i;events.push_back(n);
  }
  tr.beats=llround(double(i)/rate*tempo/60*(1LL<<31));
  tr.seconds=llround(double(i)/rate*(1LL<<31));
  tr.barno=tr.beats/(4LL<<31);tr.bar=tr.barno*(4LL<<31);
  Process pr{i,N,&tr,&ins,outs,1,3,&in,&out};
  if(!p->process(p,&pr))return fail("Process");
  if(fwrite(a[2],sizeof(float),2*N,stdout)!=2*N)return fail("Output");
 }
 p->stop(p);p->deact(p);p->destroy(p);e->deinit();return 0;
}
