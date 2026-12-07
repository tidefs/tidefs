(* Only the full-ring rejection of an already valid front region is changed.
   Absent all terminal discriminants, no matching close can exist. The fast
   path does not add, remove, commit, persist, or grant authority to records. *)
From Stdlib Require Import List Bool Arith Lia.
Import ListNotations.
Inductive Record := Begin (id : nat) | Payload | Commit (id : nat) | Abort (id : nat).
Definition terminal (r : Record) : bool :=
  match r with Commit _ | Abort _ => true | _ => false end.
Definition count (rs : list Record) : nat := length (filter terminal rs).
Definition closes (id : nat) (r : Record) : bool :=
  match r with Commit n | Abort n => Nat.eqb id n | _ => false end.
Lemma count_append : forall a b, count (a ++ b) = count a + count b.
Proof. intros; unfold count; rewrite filter_app, length_app; reflexivity. Qed.
Lemma count_pop : forall pre live post,
  count (pre ++ live ++ post) - count pre - count post = count live.
Proof. intros; repeat rewrite count_append; lia. Qed.
Theorem no_terminal_has_no_matching_close : forall tail id,
  count tail = 0 -> find (closes id) tail = None.
Proof.
  induction tail as [|r rs IH]; intros id H; [reflexivity|].
  destruct r; cbn [count filter terminal length] in H; try discriminate;
    cbn [find closes]; apply IH; exact H.
Qed.
Theorem valid_open_prefix_fast_refusal : forall tail id,
  count (Begin id :: tail) = 0 -> find (closes id) tail = None.
Proof. intros; apply no_terminal_has_no_matching_close; exact H. Qed.
Print Assumptions count_pop.
Print Assumptions valid_open_prefix_fast_refusal.
