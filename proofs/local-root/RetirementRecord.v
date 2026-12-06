(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool Strings.String Lia.
(* Applied only after the fixed-stride catalog leaf and its frame verify.
   Recognizing a row never validates its history or admits a writer. *)
Definition shape_with {B} (both:B->B->B) (born within reserved:B) :=
  both (both born within) reserved.
Definition shape generation revision reserved :=
  shape_with andb (1 <? generation) (generation <=? revision) reserved.
Inductive kind := Filesystem | Volume.
Definition recognize tag generation revision reserved :=
  if shape generation revision reserved then
    match tag with 3 => Some Filesystem | 4 => Some Volume | _ => None end
  else None.
Theorem shape_exact g v z : shape g v z = true <-> 1 < g /\ g <= v /\ z = true.
Proof. unfold shape,shape_with;rewrite !andb_true_iff,Nat.ltb_lt,Nat.leb_le;tauto. Qed.
Theorem record_exact t g v z k : recognize t g v z=Some k <->
  t=(match k with Filesystem=>3 | Volume=>4 end) /\ 1<g /\ g<=v /\ z=true.
Proof. unfold recognize;destruct (shape g v z) eqn:E.
 - apply shape_exact in E;destruct t as [|[|[|[|[|t]]]]],k;cbn;intuition congruence.
 - split;[discriminate|intros [_ H];apply shape_exact in H;congruence]. Qed.
Local Open Scope string_scope.
Definition code := shape_with (fun a b=>a++" && "++b) "generation > 1" "generation <= revision" "row[32..].iter().all(|&b| b == 0)".
Set Printing Width 1000.
Redirect "retirement-record" Eval vm_compute in code.
