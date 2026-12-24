//! Refreshing list models in place.

use slint::{Model, VecModel};

/// Puts `rows` into `model`, touching only rows that differ by `same`.
///
/// Replacing the whole model (`set_vec`, or a new model) rebuilds every row's
/// elements. The scroll view around them is briefly shorter and clamps its scroll
/// position, so a page that refreshes on a timer could never be scrolled past that
/// point.
pub fn update<T: Clone + 'static>(model: &VecModel<T>, rows: Vec<T>, same: impl Fn(&T, &T) -> bool) {
    let old = model.row_count();
    let new = rows.len();
    for (i, row) in rows.into_iter().enumerate() {
        if i >= old {
            model.push(row);
        } else if !model.row_data(i).is_some_and(|r| same(&r, &row)) {
            model.set_row_data(i, row);
        }
    }
    for i in (new..old).rev() {
        model.remove(i);
    }
}

/// [`update`] for rows that compare with `==`.
pub fn update_eq<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    update(model, rows, |a, b| a == b);
}

/// Whether two nested models hold equal rows: a struct's `==` compares models by identity.
pub fn same_rows<T: Clone + PartialEq + 'static>(a: &slint::ModelRc<T>, b: &slint::ModelRc<T>) -> bool {
    a.row_count() == b.row_count() && a.iter().zip(b.iter()).all(|(x, y)| x == y)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use slint::{Model, ModelRc, VecModel};

    use super::*;

    fn rows(model: &VecModel<i32>) -> Vec<i32> {
        model.iter().collect()
    }

    #[test]
    fn only_differing_rows_are_compared_as_changed() {
        let model = VecModel::from(vec![1, 2, 3]);
        let differing = Cell::new(0);
        update(&model, vec![1, 5, 3], |a, b| {
            differing.set(differing.get() + usize::from(a != b));
            a == b
        });
        assert_eq!(rows(&model), [1, 5, 3]);
        assert_eq!(differing.get(), 1);
    }

    #[test]
    fn rows_grow_and_shrink_at_the_end() {
        let model = VecModel::from(vec![1, 2, 3]);
        update_eq(&model, vec![1, 2, 3, 4]);
        assert_eq!(rows(&model), [1, 2, 3, 4]);
        update_eq(&model, vec![7]);
        assert_eq!(rows(&model), [7]);
        update_eq(&model, vec![]);
        assert!(rows(&model).is_empty());
    }

    #[test]
    fn nested_models_compare_by_content() {
        let a: ModelRc<i32> = ModelRc::new(VecModel::from(vec![1, 2]));
        let b: ModelRc<i32> = ModelRc::new(VecModel::from(vec![1, 2]));
        assert!(a != b, "the premise: models compare by identity");
        assert!(same_rows(&a, &b));
        assert!(!same_rows(&a, &ModelRc::new(VecModel::from(vec![1]))));
    }
}
