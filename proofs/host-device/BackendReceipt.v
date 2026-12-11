(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Lia.
Local Open Scope N_scope.
(* A file operation may complete short. A guest data request cannot. Its
   positive result must fit the signed 32-bit ublk command result. *)
Definition limit := 2^31-1.
Definition fits want := want <=? limit.
Definition accepted want got := (want =? got) && fits want.
Lemma accepted_iff want got : accepted want got=true <-> got=want /\ want<=limit.
Proof. unfold accepted,fits; rewrite andb_true_iff,N.eqb_eq,N.leb_le; intuition congruence. Qed.
Inductive kind := Read | Write | FuaWrite.
Inductive step := Reject | CopyToSlot | Commit | Flush.
Definition after_backend k want got := if accepted want got then
 match k with Read=>CopyToSlot | Write=>Commit | FuaWrite=>Flush end else Reject.
Definition reply k want got after_ok := match after_backend k want got with
 | Reject=>None | Commit=>Some want | CopyToSlot | Flush=>if after_ok:bool then Some want else None end.
Theorem bad_count_stops k want got : got<>want \/ want>limit -> after_backend k want got=Reject.
Proof. unfold after_backend;destruct (accepted _ _) eqn:A;[apply accepted_iff in A;lia|reflexivity]. Qed.
Theorem wire_exact k want got after_ok n : reply k want got after_ok=Some n <->
 n=want /\ got=want /\ want<=limit /\ (k=Write \/ after_ok=true).
Proof. unfold reply,after_backend;destruct (accepted want got) eqn:A.
 - apply accepted_iff in A;destruct k,after_ok;intuition congruence.
 - assert (~(got=want /\ want<=limit)) by (rewrite <-accepted_iff;congruence);intuition congruence. Qed.

(* Sending the owned backend payload removes the private staging copy, not
   the kernel slot copy or its exact-count gate. *)
Definition read_handoff want payload sent :=
  if accepted want payload then reply Read want payload (accepted want sent) else None.

Theorem read_handoff_exact want payload sent n :
  read_handoff want payload sent = Some n <-> n = want /\ payload = want /\ sent = want /\ want <= limit.
Proof.
  unfold read_handoff. destruct (accepted want payload) eqn:E.
  - rewrite wire_exact. split.
    + intros [-> [P [L [D | S]]]]; [discriminate D|]. apply accepted_iff in S. intuition congruence.
    + intros [-> [P [S L]]]. repeat split; auto. right. apply accepted_iff. auto.
  - split; [discriminate|]. intros [_ [P [_ L]]]. assert (accepted want payload = true) by (apply accepted_iff; auto). congruence.
Qed.
Print Assumptions read_handoff_exact.
