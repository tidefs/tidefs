(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.
(* Admission is the result of verifying the selected root, volume and space
   under a single exclusive member claim. The claim is not released between
   these steps. A takeover error may leave a visible successor; no rollback. *)
Inductive event := TryBind | StartTakeover | DropReservation | Serve.
Section Start.
Context {Prepared Reservation Writer:Type}.
Variable reserve:Prepared->option Reservation.
Variable takeover:Prepared->option Writer.
Definition start (admitted:option Prepared) :=
 match admitted with None=>([],None) | Some p=>
 match reserve p with None=>([TryBind],None) | Some r=>
 match takeover p with None=>([TryBind;StartTakeover;DropReservation],None)
 | Some w=>([TryBind;StartTakeover;Serve],Some(r,w)) end end end.
Theorem refused_no_effect : start None=([],None).
Proof. reflexivity. Qed.
Theorem bind_failure_no_takeover p : reserve p=None -> start (Some p)=([TryBind],None).
Proof. cbn;intros ->;reflexivity. Qed.
Theorem failed_takeover_drops_only_reservation p r : reserve p=Some r -> takeover p=None ->
 start (Some p)=([TryBind;StartTakeover;DropReservation],None).
Proof. cbn;intros -> ->;reflexivity. Qed.
Theorem served_exact admitted r w : snd(start admitted)=Some(r,w) <->
 exists p, admitted=Some p /\ reserve p=Some r /\ takeover p=Some w.
Proof. destruct admitted as [p|];cbn.
 - destruct (reserve p) as [s|] eqn:R;[destruct (takeover p) as [v|] eqn:T|];cbn;
   split;try discriminate;try (intros (? & [= <-] & H & J);congruence).
   intros [= -> ->];exists p;auto.
 - split;[discriminate|intros (? & H & _);discriminate]. Qed.
End Start.
