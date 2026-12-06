(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require CheckedRowVisit.
Import ListNotations.
(* Row framing and byte->key decoding are the trusted inputs to this small
   language. Rust error variants are collapsed to None; callbacks have only
   private return state. A read operation does not authorize an effect. *)
Inductive op := Birth | TakeKey | Callback.
Inductive ending := RequireEmpty | Accept.
Definition body := [Birth;TakeKey;Callback].
Definition stop := RequireEmpty.
Section Exec.
Context {S:Type} (step:S->N->CheckedRowVisit.row->option S).
Local Abbreviation key := NamespacePath.ino.
Fixpoint run_ops ops ks r (state:S) : option(list N*S) := match ops with
 |[]=>Some(ks,state) | Birth::ops' => if (key r=?0)%N then None else run_ops ops' ks r state
 |TakeKey::ops'=>match ks with k::tail=>if (k=?key r)%N then run_ops ops' tail r state else None|[]=>None end
 |Callback::ops'=>match step state (key r) r with Some t=>run_ops ops' ks r t|None=>None end end.
Definition finish (what:ending) (ks:list N) (state:S) := match what,ks with RequireEmpty,_::_=>None|_,_=>Some state end.
Fixpoint run ops what ks rs (state:S) : option S := match rs with []=>finish what ks state |r::rest=>match run_ops ops ks r state with
 |Some(remaining,t)=>run ops what remaining rest t |None=>None end end.
Local Opaque NamespacePath.ino.
Theorem refines_visit rs ks state : Forall (fun n=>n<>0%N) ks -> run body stop ks rs state=CheckedRowVisit.visit step ks rs state.
Proof. revert ks state;induction rs as [|r rs IH];intros ks state K;destruct ks as [|k ks];try reflexivity.
 - cbn [run body run_ops CheckedRowVisit.visit];destruct (key r=?0)%N;reflexivity.
 - inversion K as [|k0 tail NZ Rest];subst. cbn [run body run_ops CheckedRowVisit.visit].
   destruct (N.eqb_spec (key r) 0%N) as [Z|Nz];[rewrite Z;destruct (N.eqb_spec k 0);congruence|].
   destruct (k=?key r)%N;[destruct (step state (key r) r);[apply IH;exact Rest|reflexivity]|reflexivity]. Qed.
End Exec.
Theorem operand {A} q (decode:CheckedRowVisit.row->option A) ks rs : Forall (fun n=>n<>0%N) ks -> NoDup ks ->
 run (CheckedRowVisit.pick q decode) body stop ks rs None=if LinkedRows.pairs ks (map NamespacePath.ino rs) then CheckedRowVisit.expected q decode rs else None.
Proof. intros K U;rewrite refines_visit by exact K;apply CheckedRowVisit.target_exact;exact U. Qed.
