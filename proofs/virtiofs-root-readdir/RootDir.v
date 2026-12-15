(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia NArith Strings.String Numbers.DecimalString.
From TideGuest Require Import DirectoryPage.
From TideGuest Require GuestFlags.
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
Definition mask abi : N := match abi with
  | GuestFlags.Strict => 0
  | GuestFlags.LinuxArm64 => 182272 (* LARGEFILE, DIRECTORY, NOFOLLOW, NONBLOCK *)
  | GuestFlags.LinuxX86_64 => N.lor GuestFlags.x86_large 65536 (* LARGEFILE, DIRECTORY *)
  end.
Definition open_gate owner root flags extra abi : option N := if negb owner then Some 13 else if negb root then Some 20 else if negb ((N.land flags 3)=?0) then Some 21 else if (N.ldiff flags (mask abi)=?0) && (extra=?0) then None else Some 95.
Theorem open_exact o r f e a : open_gate o r f e a=None <-> o=true /\ r=true /\ N.land f 3=0 /\ N.ldiff f (mask a)=0 /\ e=0.
Proof. unfold open_gate;destruct o,r;cbn;try (intuition congruence);destruct (N.eqb_spec (N.land f 3) 0),(N.eqb_spec (N.ldiff f (mask a)) 0),(N.eqb_spec e 0);cbn;intuition congruence. Qed.
Open Scope string_scope.
Definition err opt := match opt with Some n=>"Some("++NilZero.string_of_uint(N.to_uint n)++")"|None=>"None" end.
Definition digits (n:N) := NilZero.string_of_uint(N.to_uint n).
Set Printing Width 1200.
Redirect "dir-flags" Eval vm_compute in ("match abi { GuestOpenAbi::Strict => "++digits(mask GuestFlags.Strict)++", GuestOpenAbi::LinuxArm64 => "++digits(mask GuestFlags.LinuxArm64)++", GuestOpenAbi::LinuxX86_64 => "++digits(mask GuestFlags.LinuxX86_64)++" }").
Redirect "dir-open" Eval vm_compute in ("if request_owner != owner { "++err(open_gate false true 0 0 GuestFlags.Strict)++" } else if node != 1 { "++err(open_gate true false 0 0 GuestFlags.Strict)++" } else if flags & 3 != 0 { "++err(open_gate true true 1 0 GuestFlags.Strict)++" } else if flags & !mask != 0 || extra != 0 { "++err(open_gate true true 0 1 GuestFlags.Strict)++" } else { None }").

Redirect "dir-cost" Eval vm_compute in ("("++digits (N.of_nat header_bytes)++"usize + name.len()).next_multiple_of("++digits (N.of_nat alignment)++")").
