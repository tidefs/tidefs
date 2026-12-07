(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool NArith List Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope N_scope.
(* No code from the peer can grant the authority represented by Writer. The
   guard emits a storage *request*, not success. Name validation and actual
   publication are obligations of the shared namespace. *)
Inductive guard := Owner | Writer | Root | Held | Format.
Definition unlink_rules := [(Owner,13); (Writer,30); (Root,20)].
Definition barrier_rules := [(Owner,13); (Held,9); (Format,22)].
Fixpoint refused (test:guard->bool) (rules:list (guard*N)) : option N :=
  match rules with nil=>None | (g,e)::rest=>if test g then refused test rest else Some e end.
Definition unlink_gate owner writer root := refused (fun g=>match g with
 | Owner=>owner | Writer=>writer | Root=>root | _=>false end) unlink_rules.
Definition barrier_gate owner held format := refused (fun g=>match g with
 | Owner=>owner | Held=>held | Format=>format | _=>false end) barrier_rules.
Theorem unlink_exact o w r : unlink_gate o w r=None <-> o=true /\ w=true /\ r=true.
Proof. destruct o,w,r;cbn;intuition discriminate. Qed.
Theorem barrier_exact o h f : barrier_gate o h f=None <-> o=true /\ h=true /\ f=true.
Proof. destruct o,h,f;cbn;intuition discriminate. Qed.
Definition finish (denied:option N) (storage_ok:bool) :=
 match denied with Some e=>e | None=>if storage_ok then 0 else 5 end.
Theorem barrier_success o h f s : finish (barrier_gate o h f) s=0 <->
 o=true /\ h=true /\ f=true /\ s=true.
Proof. destruct o,h,f,s;cbn;intuition discriminate. Qed.
Local Open Scope string_scope.
Definition bad g := match g with Owner=>"request_owner != owner" | Writer=>"!view.is_writable()"
 | Root=>"node != 1" | Held=>"!held" | Format=>"padding != 0 || flags > 1" end.
Fixpoint render (rs:list (guard*N)) := match rs with nil=>"{ None }" | (g,e)::rest=>
 "if " ++ bad g ++ " { Some(" ++ NilZero.string_of_uint (N.to_uint e) ++ ") } else " ++ render rest end.
Set Printing Width 2000.
Redirect "unlink-gate" Eval vm_compute in render unlink_rules.
Redirect "edit-sync-gate" Eval vm_compute in render barrier_rules.
