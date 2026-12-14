(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Import ListNotations.

(* Real pages are receipt-backed bytes. The verifier first streams all of
   them into the signed logical digest, then rechecks each page against the
   digest saved in that pass. Model those tests as exact list equality. A
   generation change or an error discards the entire in-memory walk. *)
Section Transcript.
Context {Page : Type} (eq_page : forall a b : Page, {a = b} + {a <> b}).

Definition verified_pages (expected seen : list Page) :=
  if list_eq_dec eq_page expected seen then Some seen else None.

Definition read_verified_page (proof : option (list Page)) (index : nat) (page : Page) :=
  match proof with
  | Some pages =>
      match nth_error pages index with
      | Some expected => if eq_page expected page then Some page else None
      | None => None
      end
  | None => None
  end.

Theorem emitted_page_belongs_to_complete_signed_transcript expected seen index page :
  read_verified_page (verified_pages expected seen) index page = Some page ->
  seen = expected /\ nth_error expected index = Some page.
Proof.
  unfold verified_pages; destruct (list_eq_dec eq_page expected seen) as [->|N];
    [|discriminate]. simpl. destruct (nth_error seen index) as [p|]; [|discriminate].
  destruct (eq_page p page) as [->|N]; [easy|discriminate].
Qed.

Definition can_handoff exact_generation all_rows_visited :=
  exact_generation && all_rows_visited.

Theorem incomplete_walk_cannot_handoff same_generation :
  can_handoff same_generation false = false.
Proof. apply andb_false_r. Qed.

End Transcript.
