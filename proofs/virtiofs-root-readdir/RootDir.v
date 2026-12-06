(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia NArith Strings.String Numbers.DecimalString.
From TideGuest Require Import DirectoryPage.
(* Directory offsets are indices in a fixed ordered view, not byte offsets.
   Cost includes the 24-byte dirent header and the trailing alignment. *)
Definition header_bytes := 24.
Definition alignment := 8.
Definition cost n := alignment*((header_bytes+n+(alignment-1))/alignment).
Theorem aligned n : cost n mod 8=0.
Proof. unfold cost,alignment;rewrite Nat.mul_comm;apply Nat.mod_mul;lia. Qed.
Theorem fits_name n : 24+n<=cost n<24+n+8.
Proof. unfold cost,alignment,header_bytes;change (24+n <= 8*((24+n+7)/8) < 24+n+8). pose proof (Nat.div_mod (24+n+7) 8 ltac:(lia));pose proof (Nat.mod_upper_bound (24+n+7) 8 ltac:(lia));lia. Qed.
Theorem page_resumes rows k b : let got:=page cost (skipn k rows) b in
 got ++ skipn (k+List.length got) rows=skipn k rows.
Proof. apply resume_exact. Qed.
Theorem page_budget rows b : fold_right Nat.add 0 (map cost (page cost rows b))<=b.
Proof. revert b;induction rows as [|n ns IH];intro b;cbn [page];[cbn;lia|].
 destruct (Nat.leb_spec (cost n) b);cbn [map fold_right];[specialize(IH (b-cost n))|];lia. Qed.
Inductive kind := Regular (n:N) | RootDir.
Definition directory k root := match k with Some RootDir=>root | _=>false end.
Theorem directory_exact k root : directory k root=true <-> k=Some RootDir /\ root=true.
Proof. destruct k as [[n|]|],root;cbn;intuition congruence. Qed.
Local Open Scope N_scope.
Definition mask arm : N := if arm:bool then 182272 else 0. (* LARGEFILE, DIRECTORY, NOFOLLOW, NONBLOCK *)
Definition open_gate owner root flags extra arm : option N := if negb owner then Some 13 else if negb root then Some 20 else if negb ((N.land flags 3)=?0) then Some 21 else if (N.ldiff flags (mask arm)=?0) && (extra=?0) then None else Some 95.
Theorem open_exact o r f e a : open_gate o r f e a=None <-> o=true /\ r=true /\ N.land f 3=0 /\ N.ldiff f (mask a)=0 /\ e=0.
Proof. unfold open_gate;destruct o,r;cbn;try (intuition congruence);destruct (N.eqb_spec (N.land f 3) 0),(N.eqb_spec (N.ldiff f (mask a)) 0),(N.eqb_spec e 0);cbn;intuition congruence. Qed.
Open Scope string_scope.
Definition err opt := match opt with Some n=>"Some("++NilZero.string_of_uint(N.to_uint n)++")"|None=>"None" end.
Definition digits (n:N) := NilZero.string_of_uint(N.to_uint n).
Definition step c := match classify c with Scan=>"Ok(k)"|End=>"Ok(k)"|Reject=>"Err(22)" end.
Definition full b := match blocked b with Send=>"Ok(page)"|BadBuffer=>"Err(22)" end.
Set Printing Width 1200.
Redirect "dir-flags" Eval vm_compute in ("if matches!(abi, GuestOpenAbi::LinuxArm64) { "++digits(mask true)++" } else { "++digits(mask false)++" }").
Redirect "dir-open" Eval vm_compute in ("if request_owner != owner { "++err(open_gate false true 0 0 true)++" } else if node != 1 { "++err(open_gate true false 0 0 true)++" } else if flags & 3 != 0 { "++err(open_gate true true 1 0 true)++" } else if flags & !mask != 0 || extra != 0 { "++err(open_gate true true 0 1 true)++" } else { None }").
Redirect "dir-index" Eval vm_compute in ("match usize::try_from(offset) { Ok(k) if k <= count => "++step (Some Lt)++", _ => "++step None++" }").
Redirect "dir-full" Eval vm_compute in ("if page.is_empty() { "++full false++" } else { "++full true++" }").

Redirect "dir-cost" Eval vm_compute in ("("++digits (N.of_nat header_bytes)++"usize + name.len()).next_multiple_of("++digits (N.of_nat alignment)++")").
