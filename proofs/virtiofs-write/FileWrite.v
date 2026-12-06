(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope N_scope.
(* The handle table is local to this attachment: lookup by fh returns both
   the pinned node and its original access mode. Flags on WRITE cannot grant it. *)
Definition held (h:option (N*N)) node flags := match h with
 | Some (n,m) => (n=?node) && ((m=?1)||(m=?2)) && (m=?flags)
 | None => false end.
Theorem held_exact h node flags : held h node flags=true <->
 h=Some(node,flags) /\ (flags=1 \/ flags=2).
Proof. destruct h as [[n m]|];simpl;[rewrite !andb_true_iff,orb_true_iff,!N.eqb_eq; intuition congruence|intuition discriminate]. Qed.
Inductive guard := Owner | Writer | Handle | Format | Length.
Definition rules := [(Owner,13);(Writer,30);(Handle,9);(Format,95);(Length,22)].
Fixpoint refused (test:guard->bool) rs : option N := match rs with
 | []=>None | (g,e)::xs=>if test g then refused test xs else Some e end.
Definition test (owner writer valid_handle format len_ok:bool) (g:guard) := match g with
 | Owner=>owner | Writer=>writer | Handle=>valid_handle | Format=>format | Length=>len_ok end.
Definition exact size bytes := (0<?size) && (size<=?4096) && (size=?bytes).
Theorem bounded_exact s b : exact s b=true <-> 0<s /\ s<=4096 /\ s=b.
Proof. unfold exact;rewrite !andb_true_iff,N.ltb_lt,N.leb_le,N.eqb_eq;tauto. Qed.
Theorem admitted_exact o w h f l : refused (test o w h f l) rules=None <->
 o=true /\ w=true /\ h=true /\ f=true /\ l=true.
Proof. destruct o,w,h,f,l;cbn;intuition discriminate. Qed.
Local Open Scope string_scope.
Definition bad g := match g with Owner=>"request_owner != persona.owner"
 | Writer=>"!view.is_writable() || !persona.grant.permits(Grant::WRITE)" | Handle=>"!held"
 | Format=>"write_flags & !2 != 0 || padding != 0" | Length=>"size == 0 || size > 4096 || size as usize != data.len()" end.
Fixpoint render rs := match rs with []=>"{ None }" | (g,e)::xs=>
 "if " ++ bad g ++ " { Some(" ++ NilZero.string_of_uint (N.to_uint e) ++ ") } else " ++ render xs end.
Set Printing Width 2000.
Redirect "write-file-gate" Eval vm_compute in render rules.
