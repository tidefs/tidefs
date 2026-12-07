
(** val option_map : ('a1 -> 'a2) -> 'a1 option -> 'a2 option **)

let option_map f = function
| Some a -> Some (f a)
| None -> None

(** val snd : ('a1 * 'a2) -> 'a2 **)

let snd = function
| (_, y) -> y



module Nat =
 struct
 end

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l0 -> (f a) :: (map f l0)

(** val count_occ : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 -> int **)

let rec count_occ eq_dec l x =
  match l with
  | [] -> 0
  | y :: tl ->
    let n = count_occ eq_dec tl x in
    if eq_dec y x then Stdlib.Int.succ n else n

type dir = (int * int) list

(** val lookup : int -> dir -> int option **)

let rec lookup k = function
| [] -> None
| p :: tl -> let (key, ino) = p in if (=) k key then Some ino else lookup k tl

(** val erase : int -> dir -> dir **)

let rec erase k = function
| [] -> []
| p :: tl ->
  let (key, ino) = p in if (=) k key then tl else (key, ino) :: (erase k tl)

(** val links : int -> dir -> int **)

let links i d =
  count_occ (=) (map snd d) i

type edit =
| Link of int * int
| Unlink of int

type reply =
| OK
| Missing
| Exists

(** val step : dir -> edit -> reply * dir **)

let step d = function
| Link (src, dst) ->
  (match lookup src d with
   | Some i ->
     (match lookup dst d with
      | Some _ -> (Exists, d)
      | None -> (OK, ((dst, i) :: d)))
   | None -> (Missing, d))
| Unlink key ->
  (match lookup key d with
   | Some _ -> (OK, (erase key d))
   | None -> (Missing, d))

(** val by_name : dir -> int -> (int * int) option **)

let by_name d k =
  option_map (fun i -> (i, (links i d))) (lookup k d)
