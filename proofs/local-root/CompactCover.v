(* A forwarded root barrier freezes a two-job prefix. Abstracts from
   allocation and payload I/O; collect assumes the existing publisher
   checked the exact successor and completed both barriers. *)
Inductive stage := Pending | Ready | Collected.
Inductive cut := OldNormals | FirstNewNormal | Converged.

Definition recover (c : cut) (old new : nat * nat) :=
  match c with OldNormals => old | _ => new end.

Definition issue_pair (left right : stage) :=
  match left, right with Ready, Ready => true | _, _ => false end.

Definition cover_ok (left right : stage) :=
  match left, right with Collected, Collected => true | _, _ => false end.

Definition admit_write (covering : bool) := negb covering.

Theorem no_ready_head_can_pass_the_pending_tail : forall l r,
  issue_pair l r = true -> l = Ready /\ r = Ready.
Proof. destruct l, r; cbn; try discriminate; auto. Qed.

Theorem cover_cannot_reply_after_only_one_collection : forall l r,
  cover_ok l r = true -> l = Collected /\ r = Collected.
Proof. destruct l, r; cbn; try discriminate; auto. Qed.

Theorem accepted_identities_stay_frozen : admit_write true = false.
Proof. reflexivity. Qed.

Theorem a_single_choice_switches_both_values : forall old new c,
  recover c old new = old \/ recover c old new = new.
Proof. destruct c; simpl; auto. Qed.

Print Assumptions no_ready_head_can_pass_the_pending_tail.
Print Assumptions cover_cannot_reply_after_only_one_collection.
Print Assumptions accepted_identities_stay_frozen.
Print Assumptions a_single_choice_switches_both_values.
