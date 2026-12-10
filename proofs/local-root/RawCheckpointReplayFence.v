(* A live online checkpoint must not select from a divergent predecessor.
   The Store supplies the comparison and I/O result; this model does not
   validate media, establish Rust refinement, or model a reopen. *)
Inductive replay := Exact | Diverged | ReadFailed.
Inductive decision := Select | Retry | Reopen.

Definition inspect (result : replay) : decision :=
  match result with Exact => Select | Diverged => Reopen | ReadFailed => Retry end.

Definition writer_open (was_open : bool) (result : decision) : bool :=
  match result with Reopen => false | _ => was_open end.

Theorem divergent_prefix_stops_selection_and_mutation :
  forall was_open,
    inspect Diverged <> Select /\ writer_open was_open (inspect Diverged) = false.
Proof. intro; split; [discriminate | reflexivity]. Qed.

Theorem interrupted_read_does_not_change_the_writer :
  forall was_open,
    inspect ReadFailed <> Select /\ writer_open was_open (inspect ReadFailed) = was_open.
Proof. intro; split; [discriminate | reflexivity]. Qed.

Theorem old_fence_cannot_be_cleared_by_a_later_replay :
  forall result, writer_open false (inspect result) = false.
Proof. now destruct result. Qed.

Print Assumptions divergent_prefix_stops_selection_and_mutation.
Print Assumptions interrupted_read_does_not_change_the_writer.
Print Assumptions old_fence_cannot_be_cleared_by_a_later_replay.

(* Only a read interrupted before returning bytes gets the second attempt.
   The same request supplies that result; selection is not part of this step. *)
Inductive read_result := Data | Interrupted | Failed.
Definition prefix_read (first second : read_result) : read_result :=
  match first with Interrupted => second | _ => first end.

Theorem completed_read_is_not_replaced : forall second,
  prefix_read Data second = Data /\ prefix_read Failed second = Failed.
Proof. now split. Qed.

Theorem an_interrupted_retry_cannot_provide_data :
  prefix_read Interrupted Interrupted <> Data.
Proof. discriminate. Qed.

Print Assumptions completed_read_is_not_replaced.
Print Assumptions an_interrupted_retry_cannot_provide_data.
