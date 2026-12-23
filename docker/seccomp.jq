# Linux x86-64. The monitor uses CLONE_NEWUSER | CLONE_NEWPID | SIGCHLD.
.syscalls += [
  {"names":["clone"], "action":"SCMP_ACT_ALLOW",
   "args":[{"index":0, "value":805306385, "op":"SCMP_CMP_EQ"}]},
  {"names":["unshare","mount","umount2","pivot_root","sethostname","setdomainname"],
   "action":"SCMP_ACT_ALLOW"}
]
