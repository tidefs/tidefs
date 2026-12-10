From Stdlib Require Import Bool List.
Import ListNotations.

Definition may_reuse current_epoch same_bytes (members : list bool) :=
  current_epoch && same_bytes &&
  match members with [true; true; true] => true | _ => false end.

Theorem reuse_requires_every_member : forall epoch same members observed,
  may_reuse epoch same members = true -> In observed members -> observed = true.
Proof.
  intros epoch same members observed H Hin.
  unfold may_reuse in H. apply andb_true_iff in H as [_ H].
  destruct members as [|[|] [|[|] [|[|] [|x tail]]]]; try discriminate.
  simpl in Hin. destruct Hin as [<- | [<- | [<- | []]]]; reflexivity.
Qed.

Theorem changed_or_stale_tables_cannot_be_reused : forall epoch same members,
  epoch = false \/ same = false -> may_reuse epoch same members = false.
Proof. intros epoch same members [-> | ->]; unfold may_reuse; now simpl || rewrite andb_false_r. Qed.

Print Assumptions reuse_requires_every_member.
Print Assumptions changed_or_stale_tables_cannot_be_reused.
