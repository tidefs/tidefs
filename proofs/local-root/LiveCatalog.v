(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Strings.String.
Import ListNotations.
(* Each map key is an already verified live ID. The value in this projection
   is only the kind (true for a volume); contents and geometry may change. *)
Definition row_with {K A:Type} (choose:K -> A -> A -> A) old volume filesystem := choose old volume filesystem.
Section History.
Context {Id:Type}.
Definition agrees old (next:option bool) := row_with
  (fun (k:bool) (v f:bool) => if k then v else f) old
  (match next with Some true => true | _ => false end)
  (match next with Some false => true | _ => false end).
Fixpoint first_change (rows:list (Id*bool)) (find:Id->option bool) :=
 match rows with []=>None | (id,k)::rest=>if agrees k (find id) then first_change rest find else Some id end.
Lemma agrees_exact k n : agrees k n=true <-> n=Some k.
Proof. destruct k,n as [[]|];cbn;intuition congruence. Qed.
Theorem unchanged_exact rows find : first_change rows find=None <->
 forall id k, In (id,k) rows -> find id=Some k.
Proof. induction rows as [|[i b] rest IH];cbn.
 - split;[intuition|reflexivity].
 - destruct (agrees b (find i)) eqn:E.
   + apply agrees_exact in E;rewrite IH;split;intros H id k.
     * intros [[= <- <-]|A];auto.
     * intro A;apply H;auto.
   + split;[discriminate|intro H]. specialize (H i b (or_introl eq_refl));apply agrees_exact in H;congruence.
Qed.
Theorem reports_prior_id rows find id : first_change rows find=Some id ->
 exists k, In (id,k) rows /\ find id<>Some k.
Proof. induction rows as [|[i b] rest IH];cbn;[discriminate|].
 destruct (agrees b (find i)) eqn:E;intro H.
 - destruct (IH H) as [k [A B]];exists k;auto.
 - inversion H;subst;exists b;split;auto. intro K;apply agrees_exact in K;congruence.
Qed.
Definition check_previous (old:option(list (Id*bool))) find :=
  match old with None=>None | Some rows=>first_change rows find end.
Theorem oldest_unconstrained find : check_previous None find=None.
Proof. reflexivity. Qed.
End History.
(* Emit the same total choice for both live variants. Missing is not a kind;
   a volume match does not inspect its geometry. *)
Local Open Scope string_scope.
Definition code := row_with (fun k v f:string=>"match "++k++" { Dataset::Volume(_) => "++v++", Dataset::Filesystem(_) => "++f++" }")
  "prior" "matches!(next, Some(Dataset::Volume(_)))" "matches!(next, Some(Dataset::Filesystem(_)))".
Set Printing Width 1000.
Redirect "live-catalog" Eval vm_compute in code.
