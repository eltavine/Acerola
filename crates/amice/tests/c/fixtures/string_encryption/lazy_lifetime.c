// The published address and the pointer retained by save() outlive this frame.
const char *published;
extern void save(const char *);
extern int inspect(const char * __attribute__((noescape)));

void publish(void) { published = "shared after return"; }
void forward(void) { save("saved by callee"); }
int local_only(void) { return inspect("local data"); }
const char *offset(int i) { return &"offset pointer"[i]; }
