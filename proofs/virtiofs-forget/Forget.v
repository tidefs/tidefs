(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool NArith Lia Strings.String.
Import ListNotations.
Local Open Scope N_scope.
(* One snapshotted readable direct descriptor, no extensions, single FORGET.
   Address authorization and the live FUSE session are external to this model. *)
Record input := I { flags:N; desc_len:N; wire_len:N; opcode:N; extlen:N; node:N; nlookup:N }.
Definition valid q := flags q=0 /\ desc_len q=48 /\ wire_len q=48 /\ opcode q=2 /\ extlen q=0 /\ 0<node q /\ 0<nlookup q.
Definition accept q := (flags q =? 0) && (desc_len q =? 48) && (wire_len q =? 48) && (opcode q =? 2) && (extlen q =? 0) && (0 <? node q) && (0 <? nlookup q).
Theorem accept_exact q : accept q=true <-> valid q.
Proof. unfold accept,valid;rewrite !andb_true_iff,!N.eqb_eq,!N.ltb_lt;tauto. Qed.
Inductive op := ApplyForget | UsedZero | ReleaseIndex | WriteFuseReply.
Definition schedule := [ApplyForget;UsedZero;ReleaseIndex].
Fixpoint attempts (ok:op->bool) xs := match xs with []=>[] | x::rest=>x::(if ok x then attempts ok rest else []) end.
Definition dispatch q ok := if accept q then attempts ok schedule else [].
Theorem release_only_after_apply_and_used q ok : In ReleaseIndex (dispatch q ok) -> valid q /\ ok ApplyForget=true /\ ok UsedZero=true.
Proof. unfold dispatch;destruct (accept q) eqn:E;[apply accept_exact in E|];cbn;[destruct (ok ApplyForget), (ok UsedZero), (ok ReleaseIndex)|];simpl;intuition congruence. Qed.
Theorem no_fuse_reply q ok : ~In WriteFuseReply (dispatch q ok).
Proof. unfold dispatch;destruct (accept q);cbn;[destruct (ok ApplyForget),(ok UsedZero),(ok ReleaseIndex)|];simpl;intuition discriminate. Qed.
Theorem at_most_once q ok : NoDup (dispatch q ok).
Proof. unfold dispatch;destruct (accept q);cbn;[destruct (ok ApplyForget),(ok UsedZero),(ok ReleaseIndex)|];simpl;repeat constructor;simpl;intuition discriminate. Qed.
Open Scope string_scope.
Definition token a := match a with ApplyForget=>"apply(request)?;" | UsedZero=>"used.element(0)?;" | ReleaseIndex=>"used.release()?;" | WriteFuseReply=>"write_fuse_reply()?;" end.
Fixpoint emit xs := match xs with []=>"Ok(())"|a::rest=>token a ++ " " ++ emit rest end.
Redirect "forget-completion" Eval vm_compute in ("{ " ++ emit schedule ++ " }").
