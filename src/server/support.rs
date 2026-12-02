//! Defaults that primitives derive from their type's name, and other small helpers.

use laravel::str::Str;

/// The last segment of a type's path, without generics: `CurrentWeatherTool` for
/// `app::mcp::tools::CurrentWeatherTool`.
#[must_use]
pub fn class_basename<T: ?Sized>() -> &'static str {
    let name = std::any::type_name::<T>();
    let name = name.split('<').next().unwrap_or(name);

    name.rsplit("::").next().unwrap_or(name)
}

/// The default name of a primitive: its type's name in kebab case, such as
/// `current-weather-tool`.
#[must_use]
pub fn default_name<T: ?Sized>() -> String {
    class_basename::<T>().kebab()
}

/// The default title and description of a primitive: its type's name as a headline, such as
/// `Current Weather Tool`.
#[must_use]
pub fn default_title<T: ?Sized>() -> String {
    class_basename::<T>().headline()
}
